//! Native journal ownership is explicitly carried into delegated workers.
use super::SessionJournal;
use crate::{
    agents::Agent,
    permissions::ToolEvent,
    runtime::context::{ContextPreparationRequest, PreparedContext, RuntimeContext},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};
thread_local! {static TRACE:RefCell<Option<Trace>>=const{RefCell::new(None)};}
#[derive(Clone)]
pub(crate) struct Trace {
    journal: SessionJournal,
    turn: String,
    run: Option<String>,
    parent_run: Option<String>,
    fork_cursor: Option<super::ContextCursor>,
    read_grants: BTreeMap<u64, BTreeSet<String>>,
    read_index: std::sync::Arc<std::sync::Mutex<ReadIndex>>,
}
#[derive(Default)]
struct ReadIndex {
    last_sequence: u64,
    parents: BTreeMap<String, String>,
}
pub(crate) struct Guard {
    previous: Option<Trace>,
    _diagnostics: crate::diagnostics::SessionTraceGuard,
}
pub(crate) fn current() -> Option<Trace> {
    TRACE.with(|trace| trace.borrow().clone())
}
pub(crate) fn enter(trace: Trace) -> Guard {
    let diagnostics =
        crate::diagnostics::session_trace(&trace.journal.id().to_string(), &trace.turn);
    Guard {
        previous: TRACE.with(|current| current.replace(Some(trace))),
        _diagnostics: diagnostics,
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        TRACE.with(|trace| trace.replace(self.previous.take()));
    }
}
impl Trace {
    pub(crate) fn journal(&self) -> &SessionJournal {
        &self.journal
    }

    pub fn root(journal: SessionJournal, turn: &str) -> Self {
        Self {
            journal,
            turn: turn.into(),
            run: None,
            parent_run: None,
            fork_cursor: None,
            read_grants: BTreeMap::new(),
            read_index: Default::default(),
        }
    }
    pub fn freeze(&self) -> Result<Self, String> {
        self.check()?;
        let mut trace = self.clone();
        if trace.fork_cursor.is_none() {
            trace.fork_cursor = Some(self.journal.metadata()?.context_cursor);
        }
        Ok(trace)
    }
    pub(crate) fn freeze_for_readback(&self, include_parent: bool) -> Result<Self, String> {
        let mut frozen = self.freeze()?;
        frozen.read_grants.clear();
        if !include_parent {
            return Ok(frozen);
        }
        let events = self.journal.snapshot_events()?;
        let selection = events
            .iter()
            .rev()
            .find(|e| {
                e.data["agentRunId"].as_str() == self.run.as_deref()
                    && matches!(
                        e.kind.as_str(),
                        "context_prepared" | "child_context_prepared"
                    )
            })
            .map(|e| e.data.get("selection").unwrap_or(&e.data));
        if let Some(selection) = selection {
            let ids = selection["historyItemIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .chain(
                    selection["manifest"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|item| {
                            if item["mode"] != "selected" {
                                return None;
                            }
                            let id = item["itemId"].as_str()?;
                            let (sequence, part) = id.split_once(':')?;
                            let pointer = part.strip_suffix(":v1")?;
                            let sequence = sequence.parse::<u64>().ok()?;
                            let raw = events
                                .iter()
                                .find(|e| e.sequence == sequence)?
                                .data
                                .pointer(pointer)?;
                            let output = raw.as_str()?;
                            let hash = format!("{:x}", Sha256::digest(output.as_bytes()));
                            (item["sha256"].as_str() == Some(hash.as_str())).then_some(id)
                        }),
                );
            for id in ids {
                let Some((sequence, part)) = id.split_once(':') else {
                    continue;
                };
                let Some(pointer) = part.strip_suffix(":v1") else {
                    continue;
                };
                let Ok(sequence) = sequence.parse::<u64>() else {
                    continue;
                };
                let Some(event) = events.iter().find(|e| e.sequence == sequence) else {
                    continue;
                };
                if event.data.pointer(pointer).is_some()
                    && self.can_read_part(event, pointer, &events)
                {
                    frozen
                        .read_grants
                        .entry(sequence)
                        .or_default()
                        .insert(pointer.into());
                }
            }
        }
        Ok(frozen)
    }
    fn owns_read_event(&self, event: &super::SessionEvent, events: &[super::SessionEvent]) -> bool {
        let Some(own) = self.run.as_deref() else {
            return true;
        };
        let Some(mut run) = event.data["agentRunId"].as_str() else {
            return false;
        };
        let mut visited = BTreeSet::new();
        while visited.insert(run) {
            if run == own {
                return true;
            }
            let Some(parent) = events.iter().find_map(|e| {
                (e.data["agentRunId"].as_str() == Some(run))
                    .then(|| e.data["parentAgentRunId"].as_str())
                    .flatten()
            }) else {
                return false;
            };
            run = parent;
        }
        false
    }
    fn can_read_part(
        &self,
        event: &super::SessionEvent,
        pointer: &str,
        events: &[super::SessionEvent],
    ) -> bool {
        self.owns_read_event(event, events)
            || self.read_grants.get(&event.sequence).is_some_and(|parts| {
                parts.iter().any(|part| {
                    pointer == part
                        || pointer
                            .strip_prefix(part)
                            .is_some_and(|rest| rest.starts_with('/'))
                })
            })
    }
    pub(crate) fn read_snapshot(
        &self,
        args: &super::readback::ReadArgs,
    ) -> Result<super::readback::ReadSnapshot, String> {
        self.check()?;
        let scope = serde_json::to_vec(&(self.journal.id(), &self.run, &self.read_grants))
            .map_err(|_| "Could not fingerprint session read scope")?;
        let scope_digest = format!("{:x}", Sha256::digest(scope));
        let mut index = self
            .read_index
            .lock()
            .map_err(|_| "Session read index unavailable")?;
        self.journal.with_events(|events| {
            let first_new = events.partition_point(|event| event.sequence <= index.last_sequence);
            for event in &events[first_new..] {
                if let (Some(run), Some(parent)) = (
                    event.data["agentRunId"].as_str(),
                    event.data["parentAgentRunId"].as_str(),
                ) {
                    index
                        .parents
                        .entry(run.into())
                        .or_insert_with(|| parent.into());
                }
            }
            index.last_sequence = events.last().map_or(0, |event| event.sequence);
            let (_, end, sequence) = args.bounds(index.last_sequence)?;
            let first = events.partition_point(|event| event.sequence < sequence);
            let last = events.partition_point(|event| event.sequence < end);
            let mut selected = Vec::new();
            for event in &events[first.min(last)..last] {
                let owns = match self.run.as_deref() {
                    None => true,
                    Some(own) => {
                        let mut run = event.data["agentRunId"].as_str();
                        let mut seen = BTreeSet::new();
                        let mut allowed = false;
                        while let Some(current) = run {
                            if current == own {
                                allowed = true;
                                break;
                            }
                            if !seen.insert(current) {
                                break;
                            }
                            run = index.parents.get(current).map(String::as_str);
                        }
                        allowed
                    }
                };
                let data = if owns {
                    Some(event.data.clone())
                } else {
                    self.read_grants.get(&event.sequence).map(|parts| {
                        let fields: serde_json::Map<String, Value> = parts
                            .iter()
                            .filter_map(|part| {
                                event
                                    .data
                                    .pointer(part)
                                    .map(|value| (part.clone(), value.clone()))
                            })
                            .collect();
                        json!({"fields":fields,"withheld":true})
                    })
                };
                if let Some(data) = data {
                    selected.push(super::readback::ReadEvent {
                        sequence: event.sequence,
                        kind: event.kind.clone(),
                        turn_id: event.turn_id.clone(),
                        timestamp: event.timestamp,
                        agent_run_id: event.data["agentRunId"].as_str().map(str::to_owned),
                        truncated: event.truncated,
                        content: serde_json::to_string(&data)
                            .map_err(|_| "Could not encode session evidence")?,
                    });
                    if selected.len() == 2 {
                        break;
                    }
                }
            }
            Ok(super::readback::ReadSnapshot {
                scope_digest,
                last_sequence: index.last_sequence,
                events: selected,
            })
        })
    }
    pub fn child(&self, run: &str) -> Self {
        Self {
            run: Some(run.into()),
            parent_run: self.run.clone(),
            fork_cursor: self
                .fork_cursor
                .clone()
                .or_else(|| self.journal.metadata().ok().map(|m| m.context_cursor)),
            ..self.clone()
        }
    }
    pub fn active(&self) -> bool {
        self.journal
            .metadata()
            .is_ok_and(|m| m.active_turn.as_deref() == Some(&self.turn))
    }
    pub fn check(&self) -> Result<(), String> {
        self.journal.check()?;
        if self.active() {
            Ok(())
        } else {
            Err("Session turn has ended".into())
        }
    }
    pub fn record(&self, kind: &str, mut data: Value) -> Result<(), String> {
        if kind == "child_run_finished" {
            self.journal.check()?;
        } else {
            self.check()?;
        }
        if let Some(run) = &self.run {
            data["agentRunId"] = json!(run);
        }
        if let Some(parent) = &self.parent_run {
            data["parentAgentRunId"] = json!(parent);
        }
        self.journal.record(&self.turn, kind, data)?;
        Ok(())
    }
    pub fn event(&self, event: &ToolEvent) -> Result<(), String> {
        self.check()?;
        self.journal
            .record_runtime_event_scoped(&self.turn, event, self.run.as_deref())
    }
}
pub(crate) struct WorkerContext<'a> {
    pub inner: &'a mut dyn RuntimeContext,
    pub trace: Option<&'a Trace>,
}
impl RuntimeContext for WorkerContext<'_> {
    fn record_accepted_response(&mut self, call_id: &str) -> Result<(), String> {
        self.check_cancelled()?;
        self.record_step("response_accepted", json!({"callId":call_id}))?;
        self.inner.record_accepted_response(call_id)
    }

    fn record_reasoning(
        &mut self,
        call_id: &str,
        model: &str,
        content: &str,
    ) -> Result<(), String> {
        self.check_cancelled()?;
        self.record_step(
            "model_reasoning",
            json!({"callId":call_id,"model":model,"content":content}),
        )?;
        self.inner.record_reasoning(call_id, model, content)
    }
    fn check_cancelled(&self) -> Result<(), String> {
        if let Some(trace) = self.trace {
            trace.check()?;
        }
        self.inner.check_cancelled()
    }
    fn record_step(&self, kind: &str, data: Value) -> Result<(), String> {
        if let Some(trace) = self.trace {
            trace.record(kind, data)?;
        }
        Ok(())
    }
    fn prepare(
        &mut self,
        agent: &dyn Agent,
        request: ContextPreparationRequest<'_>,
        events: &mut dyn FnMut(&ToolEvent),
    ) -> Result<PreparedContext, String> {
        self.prepare_with_control(agent, request, events, &|| false)
    }
    fn prepare_with_control(
        &mut self,
        agent: &dyn Agent,
        request: ContextPreparationRequest<'_>,
        events: &mut dyn FnMut(&ToolEvent),
        interrupted: &dyn Fn() -> bool,
    ) -> Result<PreparedContext, String> {
        self.check_cancelled()?;
        let prepared = self.inner.prepare_with_control(
            agent,
            ContextPreparationRequest { ..request },
            events,
            &|| interrupted() || self.trace.is_some_and(|t| t.check().is_err()),
        )?;
        if let Some(trace) = self.trace {
            let history_ids = trace
                .read_grants
                .iter()
                .flat_map(|(sequence, parts)| {
                    parts
                        .iter()
                        .map(move |part| format!("{sequence}:{part}:v1"))
                })
                .collect::<Vec<_>>();
            trace.record("child_context_prepared",json!({"historyItemIds":history_ids,"manifest":[],"source":"frozen_child_snapshot_and_current_continuation","parentCursor":trace.fork_cursor,"historyMessages":prepared.history.len(),"historyFingerprint":crate::conversations::memory_fingerprint(&prepared.history)?,"input":request.input,"inputSha256":format!("{:x}",Sha256::digest(request.input.as_bytes())),"model":agent.model_name(),"maxOutputTokens":prepared.max_output_tokens,"imageCount":request.images.len(),"toolNames":request.tools.iter().map(|t|&t.name).collect::<Vec<_>>()}))?;
        }
        Ok(prepared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agents::{LocalAgent, LocalAgentDefinition},
        models::{ModelProvider, ModelRequest},
        observability::ObservabilityConfig,
        runtime::context::StaticContext,
        sessions::{ContextCursor, SessionStore},
    };
    struct Model;
    impl ModelProvider for Model {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            unreachable!()
        }
    }
    #[test]
    fn frozen_child_context_retains_originating_parent_cursor() {
        let data = tempfile::tempdir().unwrap();
        let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
        let journal = store
            .open(None, None, chrono::Utc::now().fixed_offset())
            .unwrap();
        let turn = journal.start_turn("task").unwrap();
        journal
            .prepare_context(
                &turn,
                ContextCursor {
                    history_message_start: 2,
                    ..Default::default()
                },
                json!({}),
            )
            .unwrap();
        let child = Trace::root(journal.clone(), &turn).child("child-run");
        // Root continues while the child is queued or waiting for a tool.
        journal
            .prepare_context(
                &turn,
                ContextCursor {
                    history_message_start: 8,
                    ..Default::default()
                },
                json!({}),
            )
            .unwrap();
        let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
        let agent = LocalAgent::new(definition, Box::new(Model));
        let mut inner = StaticContext {
            reasoning_indices: vec![],
            latest_cycle_start: 0,
            history: (&[] as &[crate::conversations::ConversationMessage]).into(),
            activity_context: None,
        };
        let mut context = WorkerContext {
            inner: &mut inner,
            trace: Some(&child),
        };
        context.record_accepted_response("first").unwrap();
        context
            .record_reasoning("first", "fake", "OLD_CHILD_THINKING")
            .unwrap();
        context
            .record_accepted_response("without-reasoning")
            .unwrap();
        let selected = context
            .prepare(
                &agent,
                ContextPreparationRequest {
                    input: "child task",
                    tools: &[],
                    images: &[],
                    latest_usage: None,
                },
                &mut |_| {},
            )
            .unwrap();
        assert!(selected.history.is_empty());
        assert_eq!(
            journal
                .events()
                .unwrap()
                .iter()
                .filter(|e| e.kind == "response_accepted")
                .count(),
            2
        );
        context
            .prepare(
                &agent,
                ContextPreparationRequest {
                    input: "child task",
                    tools: &[],
                    images: &[],
                    latest_usage: None,
                },
                &mut |_| {},
            )
            .unwrap();
        let events = journal.events().unwrap();
        assert_eq!(
            events.last().unwrap().data["parentCursor"]["historyMessageStart"],
            2
        );
        assert_eq!(
            journal
                .metadata()
                .unwrap()
                .context_cursor
                .history_message_start,
            8
        );
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::{observability::ObservabilityConfig, sessions::SessionStore};
    #[test]
    fn child_completion_can_be_recorded_after_parent_failure_without_reopening_the_turn() {
        let data = tempfile::tempdir().unwrap();
        let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
        let journal = store
            .open(None, None, chrono::Utc::now().fixed_offset())
            .unwrap();
        let turn = journal.start_turn("task").unwrap();
        let child = Trace::root(journal.clone(), &turn).child("run");
        child.record("child_run_started", json!({})).unwrap();
        journal.finish_turn(&turn, "failed").unwrap();
        assert!(child.check().is_err());
        child
            .record("child_run_finished", json!({"status":"cancelled"}))
            .unwrap();
        assert!(journal.metadata().unwrap().active_turn.is_none());
        assert_eq!(
            journal.events().unwrap().last().unwrap().kind,
            "child_run_finished"
        );
    }
}
