//! Bounded, tool-free JSON generation and token-counted source packing.
use super::{
    checkpoint::{Node, StructuredSummary},
    engine::Operation,
    records::{RecordBatch, RecordSelection},
    Item, RecordContext,
};
use crate::{
    models::{ModelUsage, SummaryRequest},
    sessions::SessionJournal,
};
use serde_json::{json, Value};

pub(super) struct Calls<'a, 'b> {
    pub op: &'a Operation<'b>,
    pub usage: &'a mut Vec<Option<ModelUsage>>,
    pub used: &'a mut usize,
    pub stop: &'a dyn Fn() -> bool,
    pub max: u64,
    pub input_budget: u64,
    pub failed_after_prefix: bool,
}
impl Calls<'_, '_> {
    pub fn count(&self, prompt: &str, payload: &Value) -> Result<u64, String> {
        let content = payload.to_string();
        self.op
            .agent
            .estimate_summary_with_control(
                &SummaryRequest {
                    system_prompt: prompt,
                    content: &content,
                    max_output_tokens: self.max,
                },
                self.stop,
            )?
            .map(|e| e.tokens)
            .ok_or_else(|| "Summary token accounting unavailable".into())
    }
    fn call(&mut self, prompt: &str, payload: &Value) -> Result<Option<Value>, String> {
        if (self.stop)() {
            return Err("Compaction interrupted or deadline reached".into());
        }
        if *self.used >= self.op.policy.max_summary_jobs {
            return Err("Compaction job budget exhausted".into());
        }
        if self.count(prompt, payload)? >= self.input_budget {
            return Err("Summary source exceeds model capacity".into());
        }
        *self.used += 1;
        let content = payload.to_string();
        let request = SummaryRequest {
            system_prompt: prompt,
            content: &content,
            max_output_tokens: self.max,
        };
        let retries = self
            .op
            .retry
            .max_retries
            .min(self.op.policy.max_retries_per_job);
        for attempt in 0..=retries {
            if (self.stop)() {
                return Err("Compaction interrupted or deadline reached".into());
            }
            match self.op.agent.summarize_with_control(&request, self.stop) {
                Ok(reply) => {
                    let output = reply.usage.as_ref().map(|u| u.output_tokens);
                    self.usage.push(reply.usage);
                    if (self.stop)() {
                        return Err("Compaction interrupted or deadline reached".into());
                    }
                    if reply.finish_reason == "length" {
                        return Ok(None);
                    }
                    if reply.finish_reason != "stop" || output.is_some_and(|n| n > self.max) {
                        return Err("Summary generation did not finish within its allowance".into());
                    }
                    let mut raw: Value = serde_json::from_str(&reply.content)
                        .map_err(|_| "Invalid structured summary JSON")?;
                    SessionJournal::sanitize_derived(&mut raw);
                    return Ok(Some(raw));
                }
                Err(e) if self.op.agent.is_retryable_error(&e) && attempt < retries => {
                    self.usage.push(None);
                    self.op.retry.wait(attempt + 1, self.stop)?;
                }
                Err(e) => {
                    self.usage.push(None);
                    return Err(e);
                }
            }
        }
        Err("Summary retry budget exhausted".into())
    }
    pub fn summarize(
        &mut self,
        src: &[Item],
        children: &[&Node],
        chunk: u64,
        previous_target: &str,
    ) -> Result<Node, String> {
        let mut completed = None;
        match self.summarize_inner(src, children, chunk, previous_target, &mut completed) {
            Err(error) if !(self.stop)() => {
                if let Some((length, context)) = completed {
                    self.failed_after_prefix = true;
                    prefix_node(src, children, length, context)
                } else {
                    Err(error)
                }
            }
            result => result,
        }
    }
    fn summarize_inner(
        &mut self,
        src: &[Item],
        children: &[&Node],
        chunk: u64,
        previous_target: &str,
        completed: &mut Option<(usize, RecordContext)>,
    ) -> Result<Node, String> {
        let mut sources: Vec<Value> = if children.is_empty() {
            src.iter().map(|i|json!({"itemId":i.id,"message":i.message,"fact":i.fact,"observationProvenance":i.provenance})).collect()
        } else {
            children.iter().map(|n|json!({"childId":n.id,"summary":n.summary,"sourceItemIds":n.source_item_ids})).collect()
        };
        let units: Vec<(String, usize)> = if children.is_empty() {
            src.iter().map(|i| (i.id.clone(), 1)).collect()
        } else {
            children
                .iter()
                .map(|n| (n.id.clone(), n.source_item_ids.len()))
                .collect()
        };
        let prompt = include_str!("../../../config/event-record-prompt.md");
        let mut target = previous_target.to_owned();
        let mut records = vec![];
        let mut cursor = 0;
        let mut continuations = 0;
        let mut next_limit = usize::MAX;
        let mut output_retries = 0;
        while cursor < sources.len() {
            if *self.used >= self.op.policy.max_summary_jobs
                || continuations > self.op.policy.max_continuations
            {
                if let Some((length, context)) = completed.take() {
                    return prefix_node(src, children, length, context);
                }
                return Err(
                    "Compact job or continuation budget exhausted before a complete input unit"
                        .into(),
                );
            }
            let payload_for = |part: &[Value]| {
                let facts: Vec<Value> = part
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
                    .collect();
                json!({"operation":"compact_records","sources":part,"requiredFactIds":facts,"previousTarget":target})
            };
            let overhead = self.count(prompt, &payload_for(&[]))?;
            // Binary search uses the actual provider payload counter, not event count/bytes.
            let mut lo = 0;
            let mut hi = (sources.len() - cursor).min(next_limit);
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                let tokens = self.count(prompt, &payload_for(&sources[cursor..cursor + mid]))?;
                if tokens < self.input_budget
                    && (tokens.saturating_sub(overhead) <= chunk || mid == 1)
                {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            if lo == 0 {
                // A single item can exceed the soft chunk budget, but never model capacity.
                // Split only its text at UTF-8 boundaries; retain its status and ordering.
                split_source(&mut sources, cursor)?;
                continue;
            }
            let payload = payload_for(&sources[cursor..cursor + lo]);
            let Some(raw) = self.call(prompt, &payload)? else {
                output_retries += 1;
                if output_retries > self.op.policy.max_continuations {
                    return Err("Compact output continuation budget exhausted".into());
                }
                if lo > 1 {
                    next_limit = lo.div_ceil(2);
                } else {
                    split_source(&mut sources, cursor)?;
                    next_limit = 1;
                }
                continue;
            };
            next_limit = usize::MAX;
            let batch: RecordBatch =
                serde_json::from_value(raw).map_err(|_| "Invalid compact records schema")?;
            let ids = sources[cursor..cursor + lo]
                .iter()
                .map(|s| {
                    s["itemId"]
                        .as_str()
                        .or_else(|| s["childId"].as_str())
                        .map(str::to_owned)
                        .ok_or("Missing compact source ID")
                })
                .collect::<Result<Vec<_>, _>>()?;
            let consumed = batch.consumed(&ids)?;
            if !batch.done {
                continuations += 1;
            }
            let context = batch.into_context();
            target = context.target;
            records.extend(context.records);
            cursor += consumed;
            let matches = |value: &Value, id: &str| {
                value["itemId"]
                    .as_str()
                    .or_else(|| value["childId"].as_str())
                    .is_some_and(|v| v == id || v.starts_with(&format!("{id}/")))
            };
            let count = units
                .iter()
                .take_while(|(id, _)| !sources[cursor..].iter().any(|s| matches(s, id)))
                .count();
            if count > 0
                && sources[..cursor]
                    .last()
                    .is_some_and(|last| matches(last, &units[count - 1].0))
            {
                *completed = Some((
                    units[..count].iter().map(|(_, length)| *length).sum(),
                    RecordContext {
                        target: target.clone(),
                        records: records.clone(),
                    },
                ));
            }
        }
        Node::new(
            src,
            children,
            StructuredSummary::from_records(RecordContext { target, records }, src),
        )
    }
    pub fn select(
        &mut self,
        src: &[Item],
        children: &[&Node],
        budget: u64,
        round: usize,
        locked: &std::collections::HashSet<String>,
    ) -> Result<Node, String> {
        let old = children
            .iter()
            .flat_map(|n| {
                n.summary
                    .record_context
                    .as_ref()
                    .into_iter()
                    .flat_map(|c| c.records.iter().cloned())
            })
            .collect::<Vec<_>>();
        let target = children
            .last()
            .and_then(|n| n.summary.record_context.as_ref())
            .map(|c| c.target.clone())
            .unwrap_or_default();
        let events = self.op.journal.snapshot_events()?;
        let conversation = super::items(&events, self.op.turn, self.op.policy)?;
        let recent = conversation
            .iter()
            .filter(|i| {
                matches!(
                    i.kind.as_str(),
                    "turn_started" | "user_input_accepted" | "legacy_message"
                ) && i.message.role == crate::conversations::MessageRole::User
            })
            .rev()
            .take(self.op.policy.recent_exchanges.max(1))
            .cloned()
            .collect::<Vec<_>>();
        let mut latest = json!({"conversation":recent.iter().rev().map(|i|&i.message.content).collect::<Vec<_>>()});
        if !self.op.request.input.is_empty() {
            latest["current"] = if self.op.native_envelope {
                serde_json::from_str::<Value>(self.op.request.input).ok().map(|v|json!({"request":v["original_user_request"],"latest":v["latest_user_messages"]})).unwrap_or_else(||json!(self.op.request.input))
            } else {
                json!(self.op.request.input)
            };
        }
        let protected = src.iter().any(|i| i.fact.is_some());
        let prompt = include_str!("../../../config/event-record-select-prompt.md");
        let payload_for = |part: &[super::Record], current: &Value| json!({"operation":"select_records","target":target,"latestConversation":current,"records":part,"protected":protected,"lockedIds":locked,"budgetTokens":budget,"rankingRound":round>0});
        if self.count(prompt, &payload_for(&[], &latest))? >= self.input_budget / 2 {
            // Prepare oversized conversation separately; no record choice is applied yet.
            let mut intent = recent;
            intent.reverse();
            if !self.op.request.input.is_empty() && !self.op.native_envelope {
                if let Some(mut item) = intent.last().cloned() {
                    item.id = format!("{}:current", item.id);
                    item.message.content = self.op.request.input.to_owned();
                    intent.push(item);
                }
            }
            if intent.is_empty() {
                return Err("Current conversation exceeds selector capacity".into());
            }
            let prepared = self.summarize(&intent, &[], self.input_budget / 10, "")?;
            if prepared.source_item_ids.len() != intent.len() {
                return Err("Conversation preparation did not finish".into());
            }
            latest = json!(
                prepared
                    .summary
                    .record_context
                    .ok_or("Missing prepared Target")?
                    .target
            );
        }
        let mut cursor = 0;
        let mut records = vec![];
        while cursor < old.len() {
            let mut lo = 0;
            let mut hi = old.len() - cursor;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if self.count(prompt, &payload_for(&old[cursor..cursor + mid], &latest))?
                    < self.input_budget
                {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            if lo == 0 {
                return Err("A compact record exceeds selector capacity; retain it for a larger model or budget".into());
            }
            let part = &old[cursor..cursor + lo];
            let raw = self
                .call(prompt, &payload_for(part, &latest))?
                .ok_or("Record selector output was truncated")?;
            let selection: RecordSelection =
                serde_json::from_value(raw).map_err(|_| "Invalid record selection JSON schema")?;
            if round > 0 {
                selection.validate_scores(part, locked)?;
            }
            let next = selection.apply(part, protected)?;
            if part
                .iter()
                .filter(|r| locked.contains(&r.id))
                .any(|r| !next.contains(r))
            {
                return Err(
                    "Selector rewrote an already joined record in the same operation".into(),
                );
            }
            records.extend(next);
            cursor += lo;
        }
        Node::new(
            src,
            children,
            StructuredSummary::from_records(RecordContext { target, records }, src),
        )
    }
}

fn split_source(sources: &mut Vec<Value>, cursor: usize) -> Result<(), String> {
    let source = &sources[cursor];
    let path = if source.get("message").is_some() {
        "/message/content"
    } else {
        "/summary"
    };
    let text = source
        .pointer(path)
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string())
        })
        .ok_or("Oversized summary metadata cannot be split safely")?;
    if text.len() < 2 {
        return Err("Summary prompt and protected metadata exceed model capacity".into());
    }
    let mut at = text.len() / 2;
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    if at == 0 {
        return Err("Summary item cannot fit model capacity".into());
    }
    let mut left = source.clone();
    let mut right = source.clone();
    let key = if source.get("itemId").is_some() {
        "itemId"
    } else {
        "childId"
    };
    let id = source[key].as_str().ok_or("Missing compact input ID")?;
    left[key] = json!(format!("{id}/a"));
    right[key] = json!(format!("{id}/b"));
    *left.pointer_mut(path).ok_or("Missing source text")? = json!(&text[..at]);
    *right.pointer_mut(path).ok_or("Missing source text")? = json!(&text[at..]);
    sources.splice(cursor..cursor + 1, [left, right]);
    Ok(())
}

fn prefix_node(
    src: &[Item],
    children: &[&Node],
    length: usize,
    context: RecordContext,
) -> Result<Node, String> {
    let mut covered = 0;
    let subset = children
        .iter()
        .copied()
        .take_while(|node| {
            covered += node.source_item_ids.len();
            covered <= length
        })
        .collect::<Vec<_>>();
    Node::new(
        &src[..length],
        &subset,
        StructuredSummary::from_records(context, &src[..length]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agents::{LocalAgent, LocalAgentDefinition},
        conversations::{ConversationMessage, MessageRole},
        models::{ModelProvider, ModelRequest, SummaryResponse, TokenEstimate},
        observability::ObservabilityConfig,
        runtime::context::ContextPreparationRequest,
        sessions::{SessionEvent, SessionStore},
    };
    use std::{cell::RefCell, rc::Rc};
    struct Probe(Rc<RefCell<Vec<Value>>>, Option<usize>);
    impl ModelProvider for Probe {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            panic!("not chat")
        }
        fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
            Ok(Some(TokenEstimate {
                tokens: (r.system_prompt.len() + r.user_prompt.len()) as u64,
                estimated: true,
            }))
        }
        fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
            let p: Value = serde_json::from_str(r.content).unwrap();
            self.0.borrow_mut().push(p.clone());
            if self.1 == Some(self.0.borrow().len() - 1) {
                return Err("later batch failed".into());
            }
            let last = p["sources"].as_array().unwrap().last().unwrap();
            Ok(SummaryResponse{content:json!({"target":"work","records":[{"action":"inspect","change":"read file"}],"processedThrough":last["itemId"],"done":true}).to_string(),finish_reason:"stop".into(),usage:None})
        }
    }
    fn generate_chunks(
        chunk: u64,
        max_jobs: usize,
        fail_after: Option<usize>,
    ) -> (Vec<Value>, Vec<Item>, Node) {
        let dir = tempfile::tempdir().unwrap();
        let store =
            SessionStore::new(dir.path(), ObservabilityConfig::load().unwrap().session).unwrap();
        let journal = store
            .open(None, None, chrono::Utc::now().fixed_offset())
            .unwrap();
        let time = chrono::Utc::now();
        let src = (1..=2)
            .map(|sequence| {
                let e = SessionEvent {
                    session_id: journal.id(),
                    turn_id: format!("work-{sequence}"),
                    sequence,
                    timestamp: time,
                    kind: "tool_result".into(),
                    version: 1,
                    truncated: false,
                    data: json!({"success":true}),
                };
                Item::new(
                    &e,
                    "/success",
                    ConversationMessage {
                        role: MessageRole::Assistant,
                        created_at: time,
                        content: "output ".repeat(130),
                    },
                )
            })
            .collect::<Vec<_>>();
        let seen = Rc::new(RefCell::new(vec![]));
        let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'").unwrap();
        let agent = LocalAgent::new(def, Box::new(Probe(seen.clone(), fail_after)));
        let policy = super::super::EventCompactionPolicy {
            max_summary_jobs: max_jobs,
            ..Default::default()
        };
        let retry = Default::default();
        let op = Operation {
            journal: &journal,
            agent: &agent,
            request: ContextPreparationRequest {
                input: "",
                tools: &[],
                images: &[],
                latest_usage: None,
            },
            turn: None,
            native_envelope: false,
            depth: Default::default(),
            policy: &policy,
            retry: &retry,
            interrupted: &|| false,
            progress: &mut |_| {},
        };
        let mut usage = vec![];
        let mut used = 0;
        let mut calls = Calls {
            op: &op,
            usage: &mut usage,
            used: &mut used,
            stop: &|| false,
            max: 200,
            input_budget: 5000,
            failed_after_prefix: false,
        };
        let node = calls.summarize(&src, &[], chunk, "").unwrap();
        let payloads = seen.borrow().clone();
        (payloads, src, node)
    }
    #[test]
    fn each_chunk_receives_only_its_own_native_facts() {
        let (seen, src, node) = generate_chunks(50, 12, None);
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["requiredFactIds"], json!([src[0].fact]));
        assert_eq!(seen[1]["requiredFactIds"], json!([src[1].fact]));
        assert_eq!(
            node.source_item_ids,
            src.iter().map(|i| i.id.clone()).collect::<Vec<_>>()
        );
    }
    #[test]
    fn different_turns_pack_together_when_the_token_budget_allows() {
        let (seen, src, node) = generate_chunks(5000, 12, None);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["sources"].as_array().unwrap().len(), 2);
        assert_eq!(
            seen[0]["requiredFactIds"],
            json!([src[0].fact, src[1].fact])
        );
        assert_eq!(node.source_item_ids.len(), 2);
    }
    #[test]
    fn later_batch_failure_retains_the_completed_original_prefix() {
        let (seen, src, node) = generate_chunks(50, 12, Some(1));
        assert_eq!(seen.len(), 2);
        assert_eq!(node.source_item_ids, vec![src[0].id.clone()]);
        assert!(!node.source_item_ids.contains(&src[1].id));
    }
    #[test]
    fn job_limit_leaves_unprocessed_sources_outside_completed_coverage() {
        let (seen, src, node) = generate_chunks(50, 1, None);
        assert_eq!(seen.len(), 1);
        assert_eq!(node.source_item_ids, vec![src[0].id.clone()]);
        assert!(!node.source_item_ids.contains(&src[1].id));
    }
}
