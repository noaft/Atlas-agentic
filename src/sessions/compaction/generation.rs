//! Source turns partition events. Outbound batches schedule independent requests.
use super::{
    checkpoint::Node,
    record_ops::{prefix_node, split_source, Calls},
    records::{RecordDraft, RecordPage},
    Item, RecordContext,
};
use serde::Serialize;
use serde_json::{json, Value};

pub(crate) struct GenerationDraft {
    key: GenerationKey,
    sources: Vec<Value>,
    units: Vec<(String, usize)>,
    turns: Vec<SourceTurn>,
    completed: Option<CompletedPrefix>,
    reconciliation: Option<ReconciliationDraft>,
}
#[derive(Serialize)]
struct GenerationKey {
    request: String,
    source_ids: Vec<String>,
    source_fingerprints: Vec<String>,
    children: Vec<String>,
    chunk: u64,
    previous_target: String,
    max: u64,
    input_budget: u64,
    limits: Option<crate::models::ModelLimits>,
    independent_limits: (Option<u64>, Option<u64>),
}
struct ReconciliationDraft {
    turns: usize,
    sources: Vec<Value>,
    cursor: usize,
    target: String,
}
struct SourceTurn {
    id: String,
    start: usize,
    end: usize,
    previous_target: String,
    target: String,
    records: Vec<RecordDraft>,
    accepted_responses: usize,
    completed_records: Option<Vec<super::Record>>,
}
#[derive(Clone)]
struct CompletedPrefix {
    native_items: usize,
    turns: usize,
    context: RecordContext,
}
struct AttemptState {
    first_response: usize,
    repairs: usize,
    transport_retries: usize,
    feedback: Option<&'static str>,
}
impl AttemptState {
    fn new(turn: &SourceTurn) -> Self {
        Self {
            first_response: turn.accepted_responses,
            repairs: 0,
            transport_retries: 0,
            feedback: None,
        }
    }
}
impl SourceTurn {
    fn payload(&self, sources: &[Value], max: u64, feedback: Option<&str>) -> Value {
        let facts = sources
            .iter()
            .flat_map(|s| {
                s.get("fact")
                    .filter(|f| !f.is_null())
                    .cloned()
                    .into_iter()
                    .chain(
                        s["summary"]["requiredFactIds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .cloned(),
                    )
            })
            .collect::<Vec<_>>();
        let mut payload = json!({"operation":"compact_records","sourceTurnId":self.id,"requestIndex":self.accepted_responses+1,
            "sources":sources,"requiredFactIds":facts,"previousTarget":self.previous_target,
            "accepted":{"target":self.target,"records":self.records},"outputLimitTokens":max});
        if let Some(feedback) = feedback {
            payload["retryFeedback"] = json!(feedback);
        }
        payload
    }
    fn done(&self) -> bool {
        self.completed_records.is_some()
    }
}
fn request_key(op: &super::engine::Operation<'_>) -> Result<String, String> {
    let metadata = op.journal.metadata()?;
    Ok(super::digest(&(
        op.count_key(&metadata.authority_fingerprint()),
        op.agent.model_source(),
        metadata.context_cursor.checkpoint_id,
    )))
}
fn source_matches(value: &Value, id: &str) -> bool {
    value["itemId"]
        .as_str()
        .or_else(|| value["childId"].as_str())
        .is_some_and(|v| v == id || v.starts_with(&format!("{id}/")))
}
impl GenerationDraft {
    pub(super) fn matches_request(
        &self,
        op: &super::engine::Operation<'_>,
    ) -> Result<bool, String> {
        Ok(self.key.request == request_key(op)?)
    }
    fn planned_end(&self) -> usize {
        self.turns.last().map_or(0, |t| t.end)
    }
    fn complete(&self) -> bool {
        self.planned_end() == self.sources.len() && self.turns.iter().all(SourceTurn::done)
    }
    pub(super) fn rebase_published_prefix(
        &mut self,
        op: &super::engine::Operation<'_>,
        frontier: &super::Frontier,
    ) -> Result<(), String> {
        let Some(prefix) = self.completed.clone() else {
            return Ok(());
        };
        if !frontier.view.roots.iter().any(|n| {
            n.source_item_ids == self.key.source_ids[..prefix.native_items]
                && n.summary.record_context.as_ref() == Some(&prefix.context)
        }) {
            return Ok(());
        }
        let offset = self.turns[prefix.turns - 1].end;
        let mut covered = 0;
        let units = self
            .units
            .iter()
            .take_while(|(_, n)| {
                covered += n;
                covered <= prefix.native_items
            })
            .count();
        self.key.source_ids.drain(..prefix.native_items);
        self.key.source_fingerprints.drain(..prefix.native_items);
        if !self.key.children.is_empty() {
            self.key.children.drain(..units);
        }
        self.key.previous_target = prefix.context.target;
        self.key.request = request_key(op)?;
        self.sources.drain(..offset);
        self.units.drain(..units);
        self.turns.drain(..prefix.turns);
        for turn in &mut self.turns {
            turn.start -= offset;
            turn.end -= offset;
        }
        self.completed = None;
        self.reconciliation = None;
        Ok(())
    }
    fn plan_turn(&mut self, calls: &Calls<'_, '_>) -> Result<bool, String> {
        let start = self.planned_end();
        if start == self.sources.len() {
            return Ok(false);
        }
        // Single-request mode can retain cumulative Target chaining. Independent
        // turns in a wider batch freeze the same initial goal and reconcile later.
        let previous = if calls.op.policy.request_batch_size == 1 {
            self.turns
                .last()
                .filter(|t| t.done())
                .map(|t| t.target.clone())
                .unwrap_or_else(|| self.key.previous_target.clone())
        } else {
            self.key.previous_target.clone()
        };
        let mut turn = SourceTurn {
            id: uuid::Uuid::new_v4().to_string(),
            start,
            end: start,
            previous_target: previous.clone(),
            target: previous,
            records: vec![],
            accepted_responses: 0,
            completed_records: None,
        };
        let prompt = include_str!("../../../config/event-record-prompt.md");
        loop {
            let overhead = calls.count(prompt, &turn.payload(&[], calls.max, None))?;
            let mut lo = 0;
            let mut hi = self.sources.len() - start;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                let n = calls.count(
                    prompt,
                    &turn.payload(&self.sources[start..start + mid], calls.max, None),
                )?;
                if n < calls.input_budget
                    && (n.saturating_sub(overhead) <= self.key.chunk || mid == 1)
                {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            if lo == 0 {
                split_source(&mut self.sources, start)?;
                continue;
            }
            turn.end = start + lo;
            self.turns.push(turn);
            return Ok(true);
        }
    }
    fn prefix_candidates(&self) -> Vec<(usize, usize)> {
        let mut candidates = vec![];
        for (i, turn) in self.turns.iter().enumerate().take_while(|(_, t)| t.done()) {
            let units = self
                .units
                .iter()
                .take_while(|(id, _)| {
                    !self.sources[turn.end..]
                        .iter()
                        .any(|s| source_matches(s, id))
                })
                .count();
            if units > 0
                && self.sources[..turn.end]
                    .last()
                    .is_some_and(|s| source_matches(s, &self.units[units - 1].0))
            {
                candidates.push((i + 1, self.units[..units].iter().map(|(_, n)| *n).sum()));
            }
        }
        candidates
    }
    fn fast_target(&self, count: usize) -> Option<String> {
        let turns = &self.turns[..count];
        let mut previous = self.key.previous_target.as_str();
        let mut chained = true;
        for turn in turns {
            if turn.previous_target != previous {
                chained = false;
                break;
            }
            previous = &turn.target;
        }
        if chained {
            return Some(previous.to_owned());
        }
        let first = &turns[0].target;
        if turns.iter().all(|t| &t.target == first)
            && (self.key.previous_target.is_empty() || &self.key.previous_target == first)
        {
            return Some(first.clone());
        }
        None
    }
    fn finish_prefix(&mut self, calls: &mut Calls<'_, '_>) -> Result<(), String> {
        let candidates = self.prefix_candidates();
        let Some(&(count, native)) = candidates.last() else {
            return Err("No complete source turn covers an original input unit".into());
        };
        if self.completed.as_ref().is_some_and(|p| p.turns == count) {
            return Ok(());
        }
        let target = if let Some(target) = self.fast_target(count) {
            Ok(target)
        } else if *calls.used < calls.op.policy.max_summary_jobs {
            self.reconcile_target(calls, count)
        } else {
            Err("No job allowance remains for ordered Target reconciliation".into())
        };
        match target {
            Ok(target) => {
                self.completed = Some(CompletedPrefix {
                    native_items: native,
                    turns: count,
                    context: RecordContext {
                        target,
                        records: self.turns[..count]
                            .iter()
                            .flat_map(|t| t.completed_records.as_ref().unwrap().iter().cloned())
                            .collect(),
                    },
                });
                Ok(())
            }
            Err(error) => {
                // A smaller verified prefix can still publish without inventing
                // the Target of independently generated later turns.
                if self.completed.is_none()
                    && !self.reconciliation.as_ref().is_some_and(|r| r.cursor > 0)
                {
                    for &(n, items) in candidates.iter().rev() {
                        if let Some(target) = self.fast_target(n) {
                            self.completed = Some(CompletedPrefix {
                                native_items: items,
                                turns: n,
                                context: RecordContext {
                                    target,
                                    records: self.turns[..n]
                                        .iter()
                                        .flat_map(|t| {
                                            t.completed_records.as_ref().unwrap().iter().cloned()
                                        })
                                        .collect(),
                                },
                            });
                            break;
                        }
                    }
                }
                Err(error)
            }
        }
    }
    fn reconcile_target(
        &mut self,
        calls: &mut Calls<'_, '_>,
        count: usize,
    ) -> Result<String, String> {
        let start = self.completed.as_ref().map_or(0, |p| p.turns);
        if self
            .reconciliation
            .as_ref()
            .is_none_or(|r| r.turns != count)
        {
            let sources=self.turns[start..count].iter().map(|turn| {
                // Use only already bounded/frozen user fragments. Never attach
                // an oversized original message again after source splitting.
                let conversation=self.sources[turn.start..turn.end].iter().filter(|s|s["message"]["role"]=="user").map(|s|s["message"]["content"].clone()).collect::<Vec<_>>();
                let report=json!({"summary":{"recordContext":{"target":turn.target,"records":turn.records}},"conversation":conversation});
                json!({"itemId":format!("{}/target",turn.id),"message":{"role":"assistant","content":report.to_string()}})
            }).collect();
            let target = self.completed.as_ref().map_or_else(
                || self.key.previous_target.clone(),
                |p| p.context.target.clone(),
            );
            self.reconciliation = Some(ReconciliationDraft {
                turns: count,
                sources,
                cursor: 0,
                target,
            });
        }
        let draft = self.reconciliation.as_mut().unwrap();
        let prompt = include_str!("../../../config/event-target-reconcile-prompt.md");
        while draft.cursor < draft.sources.len() {
            if (calls.stop)() {
                return Err("Compaction interrupted or deadline reached".into());
            }
            if *calls.used >= calls.op.policy.max_summary_jobs {
                return Err("Target reconciliation allowance exhausted; progress retained".into());
            }
            let payload_for = |part: &[Value]| json!({"operation":"reconcile_target","previousTarget":draft.target,"sources":part,"outputLimitTokens":calls.max});
            let mut lo = 0;
            let mut hi = draft.sources.len() - draft.cursor;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if calls.count(
                    prompt,
                    &payload_for(&draft.sources[draft.cursor..draft.cursor + mid]),
                )? < calls.input_budget
                {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            if lo == 0 {
                split_source(&mut draft.sources, draft.cursor)?;
                continue;
            }
            let mut payload = payload_for(&draft.sources[draft.cursor..draft.cursor + lo]);
            let mut accepted = None;
            for repair in 0..=calls.op.policy.max_retries_per_job {
                let parsed = match calls.call(prompt, &payload) {
                    Ok(Some(raw)) => serde_json::from_value::<RecordPage>(raw)
                        .map_err(|_| "Invalid reconciled Target schema".to_owned())
                        .and_then(RecordPage::reconciled_target),
                    Ok(None) => Err("Target reconciliation output was truncated".into()),
                    Err(e) if e == "Invalid structured summary JSON" => Err(e),
                    Err(e) => return Err(e),
                };
                match parsed{Ok(target)=>{accepted=Some(target);break;},Err(e)if repair==calls.op.policy.max_retries_per_job=>return Err(e),Err(_)=>payload["retryFeedback"]=json!("Return complete target/records/signal JSON; records must be empty and signal must be done.")}
            }
            draft.target = accepted.expect("bounded reconciliation accepted a complete response");
            draft.cursor += lo;
        }
        Ok(self.reconciliation.take().unwrap().target)
    }
}
pub(super) fn summarize(
    calls: &mut Calls<'_, '_>,
    src: &[Item],
    children: &[&Node],
    chunk: u64,
    previous_target: &str,
) -> Result<Node, String> {
    let key = GenerationKey {
        request: request_key(calls.op)?,
        source_ids: src.iter().map(|i| i.id.clone()).collect(),
        source_fingerprints: src.iter().map(Item::fingerprint).collect(),
        children: children.iter().map(super::digest).collect(),
        chunk,
        previous_target: previous_target.into(),
        max: calls.max,
        input_budget: calls.input_budget,
        limits: calls.op.agent.model_limits()?,
        independent_limits: calls.op.agent.independent_token_limits()?,
    };
    let mut draft=calls.draft.take().filter(|d|super::digest(&d.key)==super::digest(&key)).unwrap_or_else(||GenerationDraft{key,sources:if children.is_empty(){src.iter().map(|i|if i.mask_for_compact { json!({"itemId":i.id,"omitted":"historical_thinking"}) } else { json!({"itemId":i.id,"message":i.message,"fact":i.fact,"observationProvenance":i.provenance}) }).collect()}else{children.iter().map(|n|json!({"childId":n.id,"summary":n.summary,"sourceItemIds":n.source_item_ids})).collect()},units:if children.is_empty(){src.iter().map(|i|(i.id.clone(),1)).collect()}else{children.iter().map(|n|(n.id.clone(),n.source_item_ids.len())).collect()},turns:vec![],completed:None,reconciliation:None});
    let scheduled = if draft.reconciliation.is_some() {
        Ok(())
    } else {
        schedule(calls, &mut draft)
    };
    let finalized = if !(calls.stop)() {
        draft.finish_prefix(calls)
    } else {
        Err("Compaction interrupted or deadline reached".into())
    };
    let finalize_failed = finalized.is_err();
    let result = if !(calls.stop)() {
        if let Some(prefix) = &draft.completed {
            calls.failed_after_prefix =
                scheduled.is_err() || finalized.is_err() || prefix.native_items < src.len();
            prefix_node(src, children, prefix.native_items, prefix.context.clone())
        } else {
            Err(scheduled
                .err()
                .or_else(|| finalized.err())
                .unwrap_or_else(|| "Source turns are incomplete".into()))
        }
    } else {
        Err("Compaction interrupted or deadline reached".into())
    };
    if (!draft.complete() || finalize_failed) && !(calls.op.interrupted)() {
        *calls.draft = Some(draft);
    }
    result
}
fn schedule(calls: &mut Calls<'_, '_>, draft: &mut GenerationDraft) -> Result<(), String> {
    let prompt = include_str!("../../../config/event-record-prompt.md");
    let mut attempts = draft
        .turns
        .iter()
        .map(AttemptState::new)
        .collect::<Vec<_>>();
    loop {
        if (calls.stop)() {
            return Err("Compaction interrupted or deadline reached".into());
        }
        if draft.complete() {
            return Ok(());
        }
        let remaining = calls.op.policy.max_summary_jobs.saturating_sub(*calls.used);
        if remaining == 0 {
            return Err("Compaction job budget exhausted; source turns retained".into());
        }
        let width = calls.op.policy.request_batch_size.min(remaining);
        while draft.turns.iter().filter(|t| !t.done()).count() < width
            && draft.planned_end() < draft.sources.len()
        {
            draft.plan_turn(calls)?;
            attempts.push(AttemptState::new(draft.turns.last().unwrap()));
        }
        // Leave one existing job slot for reconciliation of independent goals.
        let admission =
            if calls.op.policy.request_batch_size > 1 && draft.turns.len() > 1 && remaining > 1 {
                width.min(remaining - 1)
            } else {
                width
            };
        if calls.op.policy.request_batch_size > 1
            && remaining == 1
            && !draft.prefix_candidates().is_empty()
            && draft.turns.len() > 1
        {
            return Err("Remaining job reserved for ordered Target reconciliation".into());
        }
        let ready = draft
            .turns
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.done())
            .take(admission)
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        if ready.is_empty() {
            return Ok(());
        }
        if ready.iter().any(|&i| {
            draft.turns[i].accepted_responses - attempts[i].first_response
                > calls.op.policy.max_continuations
        }) {
            return Err("Source turn continuation allowance exhausted".into());
        }
        let payloads = ready
            .iter()
            .map(|&i| {
                let t = &draft.turns[i];
                t.payload(
                    &draft.sources[t.start..t.end],
                    calls.max,
                    attempts[i].feedback,
                )
            })
            .collect::<Vec<_>>();
        let replies = calls.call_batch(prompt, &payloads);
        let mut terminal = None;
        let mut backoff = 0;
        // All sibling outcomes are applied before acting on any error.
        for (i, reply) in ready.into_iter().zip(replies) {
            let turn = &mut draft.turns[i];
            let attempt = &mut attempts[i];
            let parsed = match reply {
                Ok(Some(raw)) => serde_json::from_value::<RecordPage>(raw)
                    .map_err(|_| "Invalid compact records schema".to_owned())
                    .and_then(|page| page.append(&mut turn.target, &mut turn.records)),
                Ok(None) => Err("Compact output was truncated".into()),
                Err(e) if calls.op.agent.is_retryable_error(&e) => {
                    if attempt.transport_retries
                        < calls
                            .op
                            .retry
                            .max_retries
                            .min(calls.op.policy.max_retries_per_job)
                    {
                        attempt.transport_retries += 1;
                        backoff = backoff.max(attempt.transport_retries);
                        continue;
                    }
                    terminal.get_or_insert(e);
                    continue;
                }
                Err(e) if e == "Invalid structured summary JSON" => Err(e),
                Err(e) => {
                    terminal.get_or_insert(e);
                    continue;
                }
            };
            match parsed {
                Ok(done) => {
                    turn.accepted_responses += 1;
                    attempt.repairs = 0;
                    attempt.transport_retries = 0;
                    attempt.feedback = None;
                    if done {
                        turn.completed_records = Some(
                            turn.records
                                .iter()
                                .cloned()
                                .map(RecordDraft::into_record)
                                .collect(),
                        );
                    }
                }
                Err(error) => {
                    if attempt.repairs >= calls.op.policy.max_retries_per_job {
                        terminal.get_or_insert(error);
                    } else {
                        attempt.repairs += 1;
                        attempt.feedback=Some("The previous response was invalid, truncated or added no new record. Return complete JSON containing target and records; use signal continue only if this source turn needs another page. Keep its sources and receipts unchanged.");
                    }
                }
            }
        }
        if let Some(error) = terminal {
            return Err(error);
        }
        if backoff > 0 {
            calls.op.retry.wait(backoff, calls.stop)?;
        }
    }
}
