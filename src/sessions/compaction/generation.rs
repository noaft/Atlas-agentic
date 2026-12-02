//! One fixed source batch may require several complete output envelopes.
use super::{
    checkpoint::Node,
    record_ops::{prefix_node, split_source, Calls},
    records::{RecordBatch, RecordDraft},
    Item, RecordContext,
};
use serde::Serialize;
use serde_json::{json, Value};

pub(crate) struct GenerationDraft {
    key: GenerationKey,
    sources: Vec<Value>,
    units: Vec<(String, usize)>,
    cursor: usize,
    target: String,
    records: Vec<super::Record>,
    completed: Option<(usize, RecordContext)>,
    pending: Option<BatchDraft>,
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
struct BatchDraft {
    end: usize,
    previous_target: String,
    target: String,
    records: Vec<RecordDraft>,
    accepted_turns: usize,
}
impl BatchDraft {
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
        let mut payload = json!({"operation":"compact_records","sources":sources,"requiredFactIds":facts,
            "previousTarget":self.previous_target,"accepted":{"target":self.target,"records":self.records},
            "generationTurn":self.accepted_turns+1,"outputLimitTokens":max});
        if let Some(feedback) = feedback {
            payload["retryFeedback"] = json!(feedback);
        }
        payload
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
impl GenerationDraft {
    pub(super) fn matches_request(
        &self,
        op: &super::engine::Operation<'_>,
    ) -> Result<bool, String> {
        Ok(self.key.request == request_key(op)?)
    }
    pub(super) fn rebase_published_prefix(
        &mut self,
        op: &super::engine::Operation<'_>,
        frontier: &super::Frontier,
    ) -> Result<(), String> {
        let Some((length, context)) = self.completed.as_ref() else {
            return Ok(());
        };
        let length = *length;
        let published = frontier.view.roots.iter().any(|node| {
            node.source_item_ids == self.key.source_ids[..length]
                && node.summary.record_context.as_ref() == Some(context)
        });
        if !published {
            return Ok(());
        }
        let mut covered = 0;
        let units = self
            .units
            .iter()
            .take_while(|(_, count)| {
                covered += count;
                covered <= length
            })
            .count();
        let next_id = &self
            .units
            .get(units)
            .ok_or("No pending source after published prefix")?
            .0;
        let offset = self
            .sources
            .iter()
            .position(|s| source_matches(s, next_id))
            .ok_or("Missing pending batch source")?;
        if self.cursor < offset || self.records.len() < context.records.len() {
            return Err("Invalid retained generation prefix".into());
        }
        self.key.source_ids.drain(..length);
        self.key.source_fingerprints.drain(..length);
        if !self.key.children.is_empty() {
            self.key.children.drain(..units);
        }
        self.key.previous_target = context.target.clone();
        self.key.request = request_key(op)?;
        self.sources.drain(..offset);
        self.units.drain(..units);
        self.cursor -= offset;
        if let Some(batch) = &mut self.pending {
            batch.end = batch
                .end
                .checked_sub(offset)
                .ok_or("Invalid pending batch range")?;
        }
        self.records.drain(..context.records.len());
        self.completed = None;
        Ok(())
    }
}
pub(super) fn summarize(
    calls: &mut Calls<'_, '_>,
    src: &[Item],
    children: &[&Node],
    chunk: u64,
    previous_target: &str,
) -> Result<Node, String> {
    let request_key = request_key(calls.op)?;
    let key = GenerationKey {
        request: request_key,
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
    let mut draft = calls.draft.take().filter(|d| super::digest(&d.key) == super::digest(&key)).unwrap_or_else(|| GenerationDraft {
        key,
        sources: if children.is_empty() { src.iter().map(|i|json!({"itemId":i.id,"message":i.message,"fact":i.fact,"observationProvenance":i.provenance})).collect() }
            else { children.iter().map(|n|json!({"childId":n.id,"summary":n.summary,"sourceItemIds":n.source_item_ids})).collect() },
        units: if children.is_empty() { src.iter().map(|i|(i.id.clone(),1)).collect() } else { children.iter().map(|n|(n.id.clone(),n.source_item_ids.len())).collect() },
        cursor:0, target:previous_target.into(), records:vec![], completed:None, pending:None,
    });
    let result = generate(calls, &mut draft, chunk);
    let node = match result {
        Ok(()) => prefix_node(
            src,
            children,
            src.len(),
            RecordContext {
                target: draft.target.clone(),
                records: draft.records.clone(),
            },
        ),
        Err(_) if !(calls.stop)() && draft.completed.is_some() => {
            calls.failed_after_prefix = true;
            let (length, context) = draft.completed.as_ref().unwrap();
            prefix_node(src, children, *length, context.clone())
        }
        Err(error) => Err(error),
    };
    if draft.cursor < draft.sources.len() && !(calls.op.interrupted)() {
        *calls.draft = Some(draft);
    }
    node
}
fn source_matches(value: &Value, id: &str) -> bool {
    value["itemId"]
        .as_str()
        .or_else(|| value["childId"].as_str())
        .is_some_and(|v| v == id || v.starts_with(&format!("{id}/")))
}
fn generate(
    calls: &mut Calls<'_, '_>,
    draft: &mut GenerationDraft,
    chunk: u64,
) -> Result<(), String> {
    let prompt = include_str!("../../../config/event-record-prompt.md");
    while draft.cursor < draft.sources.len() {
        if (calls.stop)() {
            return Err("Compaction interrupted or deadline reached".into());
        }
        if *calls.used >= calls.op.policy.max_summary_jobs {
            return Err("Compact job budget exhausted; generation draft retained".into());
        }
        if draft.pending.is_none() {
            let mut batch = BatchDraft {
                end: 0,
                previous_target: draft.target.clone(),
                target: draft.target.clone(),
                records: vec![],
                accepted_turns: 0,
            };
            let overhead = calls.count(prompt, &batch.payload(&[], calls.max, None))?;
            let mut lo = 0;
            let mut hi = draft.sources.len() - draft.cursor;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                let count = calls.count(
                    prompt,
                    &batch.payload(
                        &draft.sources[draft.cursor..draft.cursor + mid],
                        calls.max,
                        None,
                    ),
                )?;
                if count < calls.input_budget
                    && (count.saturating_sub(overhead) <= chunk || mid == 1)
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
            batch.end = draft.cursor + lo;
            draft.pending = Some(batch);
        }
        let batch = draft.pending.as_mut().unwrap();
        // A new explicitly authorized operation gets fresh limits; receipt turn
        // numbering remains monotonic across RAM resumption.
        let first_turn = batch.accepted_turns;
        let mut repairs = 0;
        let mut feedback = None;
        loop {
            if batch.accepted_turns - first_turn > calls.op.policy.max_continuations {
                return Err(
                    "Compact continuation budget exhausted; generation draft retained".into(),
                );
            }
            if (calls.stop)() {
                return Err("Compaction interrupted or deadline reached".into());
            }
            let payload =
                batch.payload(&draft.sources[draft.cursor..batch.end], calls.max, feedback);
            // Every continuation includes fixed sources plus all accepted receipts.
            let response = calls.call(prompt, &payload);
            let parsed = match response {
                Ok(Some(raw)) => serde_json::from_value::<RecordBatch>(raw).map_err(|_|"Invalid compact records schema".to_owned()).and_then(|page|page.append(&mut batch.target,&mut batch.records)),
                Ok(None) => Err("Compact output was truncated; emit fewer complete records and close the JSON envelope".into()),
                Err(error) if error=="Invalid structured summary JSON" => Err(error),
                Err(error) => return Err(error),
            };
            match parsed {
                Ok(done) => {
                    batch.accepted_turns += 1;
                    repairs = 0;
                    feedback = None;
                    if done {
                        break;
                    }
                }
                Err(error) => {
                    if repairs >= calls.op.policy.max_retries_per_job {
                        return Err(error);
                    }
                    repairs += 1;
                    feedback=Some("Previous output was invalid, truncated or made no progress. Only complete new records are accepted. Keep the same sources and receipts, emit fewer records if necessary, and return valid target/records/signal JSON.");
                }
            }
        }
        let batch = draft.pending.take().unwrap();
        draft.target = batch.target;
        draft
            .records
            .extend(batch.records.into_iter().map(RecordDraft::into_record));
        draft.cursor = batch.end;
        let matches = |value: &Value, id: &str| {
            value["itemId"]
                .as_str()
                .or_else(|| value["childId"].as_str())
                .is_some_and(|v| v == id || v.starts_with(&format!("{id}/")))
        };
        let count = draft
            .units
            .iter()
            .take_while(|(id, _)| !draft.sources[draft.cursor..].iter().any(|s| matches(s, id)))
            .count();
        if count > 0
            && draft.sources[..draft.cursor]
                .last()
                .is_some_and(|s| matches(s, &draft.units[count - 1].0))
        {
            draft.completed = Some((
                draft.units[..count].iter().map(|(_, n)| *n).sum(),
                RecordContext {
                    target: draft.target.clone(),
                    records: draft.records.clone(),
                },
            ));
        }
    }
    Ok(())
}
