//! Retry the actual session preflight against a provider that changes state mid-count.
use crate::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{
        ModelLimits, ModelProvider, ModelRequest, RetryPolicy, SummaryRequest, SummaryResponse,
        TokenEstimate,
    },
    observability::ObservabilityConfig,
    sessions::{trace, SessionStore},
    Runtime,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    NoPressure,
    Compact,
    Fallback,
    Corrupt,
}
#[derive(Default)]
struct Calls {
    counts: RefCell<Vec<String>>,
    chats: RefCell<Vec<String>>,
    summaries: Cell<usize>,
    fallback_count_failed: Cell<bool>,
}
struct FlakyCount(Scenario, Rc<Calls>);
impl ModelProvider for FlakyCount {
    fn complete(&self, r: &ModelRequest) -> Result<String, String> {
        self.1.chats.borrow_mut().push(format!("{:?}", r.history));
        Ok(r#"{"type":"final","content":"done"}"#.into())
    }
    fn is_retryable_error(&self, e: &str) -> bool {
        e == "503 counting"
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok((self.0 != Scenario::Corrupt).then_some(ModelLimits {
            context_window: 20000,
            max_output_tokens: 1000,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        let count = |tokens| {
            Ok(Some(TokenEstimate {
                tokens,
                estimated: false,
            }))
        };
        if r.user_prompt != "continue" {
            return count(100);
        }
        let history = format!("{:?}", r.history);
        let mut counts = self.1.counts.borrow_mut();
        counts.push(history.clone());
        if self.0 != Scenario::Fallback && counts.len() == 1 {
            trace::current().unwrap().record(
                "child_run_started",
                json!({"agentRunId":"worker-during-count"}),
            )?;
            return Err("503 counting".into());
        }
        if self.0 == Scenario::Fallback && self.1.summaries.get() > 0 {
            if !self.1.fallback_count_failed.replace(true) {
                return Err("503 counting".into());
            }
            return Ok(None);
        }
        count(match self.0 {
            Scenario::Compact if history.contains("old artifact") => 22000,
            Scenario::Fallback => 16000,
            _ => 3000,
        })
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.1.summaries.set(self.1.summaries.get() + 1);
        if self.0 == Scenario::Fallback {
            return Err("summary failed".into());
        }
        let payload: Value = serde_json::from_str(r.content).unwrap();
        let id = &payload["sources"][0]["itemId"];
        let content = json!({
            "intent": [{"text":"verified reduced history","evidence":"reported","sources":[id]}],
            "constraints": [], "decisions": [], "actions": [], "verification": [],
            "unresolved": [], "remaining": [], "references": [id],
            "requiredFactIds": payload["requiredFactIds"],
        })
        .to_string();
        Ok(SummaryResponse {
            content,
            finish_reason: "stop".into(),
            usage: None,
        })
    }
}

fn definition() -> LocalAgentDefinition {
    LocalAgentDefinition::from_toml(
        r#"
        name = "fake"
        display_name = "Fake"
        model_provider = "fake"
        model = "fake"
        system_prompt = "test"
        conversation_title_prompt = "title"
        [event_compaction]
        auto_enabled = true
    "#,
    )
    .unwrap()
}

fn fixture(
    scenario: Scenario,
) -> (
    tempfile::TempDir,
    ConversationStore,
    crate::conversations::ConversationMetadata,
    Runtime,
    Rc<Calls>,
) {
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let saved = store
        .create_turn(&"old artifact ".repeat(400), "answer")
        .unwrap();
    store.append_turn(&saved.id, "recent one", "a").unwrap();
    store.append_turn(&saved.id, "recent two", "a").unwrap();
    let calls = Rc::<Calls>::default();
    let agent = LocalAgent::new(definition(), Box::new(FlakyCount(scenario, calls.clone())));
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(agent)])).with_model_retry_policy(
        RetryPolicy {
            max_retries: 2,
            initial_delay_ms: 0,
            max_delay_ms: 0,
            jitter_percent: 0,
        },
    );
    (data, store, saved, runtime, calls)
}

#[test]
fn session_retries_unadmitted_counts_on_frozen_sources_and_rechecks_policy() {
    for scenario in [Scenario::NoPressure, Scenario::Compact, Scenario::Corrupt] {
        let (data, store, saved, runtime, calls) = fixture(scenario);
        let sessions =
            SessionStore::new(data.path(), ObservabilityConfig::load().unwrap().session).unwrap();
        let path = sessions.find(&saved.id).unwrap().unwrap();
        if scenario == Scenario::Corrupt {
            let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let events = doc["events"].as_array_mut().unwrap();
            let at = events
                .iter()
                .position(|e| e["kind"] == "turn_finished")
                .unwrap();
            let mut malformed = events[at].clone();
            malformed["kind"] = json!("compaction_checkpoint");
            malformed["data"] = Value::Null;
            events.insert(at, malformed);
            for (idx, e) in events.iter_mut().enumerate() {
                e["sequence"] = json!(idx + 1);
            }
            doc["metadata"]["lastSequence"] = json!(events.len());
            std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let out = ConversationService::new(&runtime, &store, 4).ask(
            "continue",
            Some(&saved.id),
            &mut |_| {},
        );
        if scenario == Scenario::Corrupt {
            assert!(out
                .unwrap_err()
                .contains("cannot verify fallback context budget"));
            assert!(calls.chats.borrow().is_empty());
            assert_eq!(before, std::fs::read(path).unwrap());
        } else {
            out.unwrap();
            let chats = calls.chats.borrow();
            assert_eq!(chats.len(), 1);
            if scenario == Scenario::Compact {
                assert!(calls.summaries.get() > 0);
                assert!(
                    chats[0].contains("verified reduced history")
                        && chats[0].contains("worker-during-count")
                );
            } else {
                assert!(!chats[0].contains("worker-during-count"));
            }
        }
        let counts = calls.counts.borrow();
        assert!(counts.len() >= 2);
        assert_eq!(counts[0], counts[1]);
    }
}

#[test]
fn session_failed_fallback_count_still_requires_a_positive_fit_on_retry() {
    let (_data, store, saved, runtime, calls) = fixture(Scenario::Fallback);
    let out =
        ConversationService::new(&runtime, &store, 4).ask("continue", Some(&saved.id), &mut |_| {});
    assert!(out
        .unwrap_err()
        .contains("fallback budget cannot be verified"));
    assert!(calls.chats.borrow().is_empty());
    assert_eq!(calls.summaries.get(), 1);
}

#[test]
fn staged_checkpoint_reuse_requires_the_current_session_margin() {
    use super::{operate, CompactionDepth, EventCompactionPolicy, Operation, TurnCompactionState};
    use crate::runtime::context::ContextPreparationRequest;

    let (data, _store, saved, _, calls) = fixture(Scenario::Compact);
    let sessions =
        SessionStore::new(data.path(), ObservabilityConfig::load().unwrap().session).unwrap();
    let journal = sessions
        .stage(Some(&saved.id), None, chrono::Utc::now().fixed_offset())
        .unwrap();
    let turn = journal.start_turn("continue").unwrap();
    let _trace = trace::enter(trace::Trace::root(journal.clone(), &turn));
    let agent = LocalAgent::new(definition(), Box::new(FlakyCount(Scenario::Compact, calls)));
    let mut state = TurnCompactionState::default();
    let mut prepare = |margin| {
        let policy = EventCompactionPolicy {
            auto_enabled: true,
            safety_margin_tokens: margin,
            ..Default::default()
        };
        operate(
            &mut Operation {
                journal: &journal,
                agent: &agent,
                request: ContextPreparationRequest {
                    input: "continue",
                    tools: &[],
                    images: &[],
                    latest_usage: None,
                },
                turn: Some(&turn),
                native_envelope: false,
                depth: CompactionDepth::Normal,
                policy: &policy,
                retry: &Default::default(),
                interrupted: &|| false,
                progress: &mut |_| {},
            },
            &mut state,
        )
    };
    assert_eq!(prepare(0).err().unwrap(), "503 counting");
    assert_eq!(prepare(0).unwrap().tokens, Some(3000));
    assert!(prepare(17900)
        .err()
        .unwrap()
        .contains("exceeds model context"));
}
