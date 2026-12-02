use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationId, ConversationService, ConversationStore},
    models::{
        ModelLimits, ModelProvider, ModelRequest, SummaryRequest, SummaryResponse, TokenEstimate,
    },
    observability::ObservabilityConfig,
    sessions::{compaction::CompactionDepth, SessionStore},
    Runtime,
};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::HashSet, rc::Rc};
struct Bounded {
    seen: Rc<RefCell<Vec<Value>>>,
}
impl ModelProvider for Bounded {
    fn model_source(&self) -> Option<atlas_agentic::settings::ModelSource> {
        Some(
            atlas_agentic::settings::providers::source_for(
                atlas_agentic::settings::ProviderId::Deepseek,
                "https://fixture.invalid",
            )
            .unwrap(),
        )
    }
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        panic!("no chat")
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 20_000,
            max_output_tokens: 2000,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        Ok(Some(TokenEstimate {
            tokens: (r.system_prompt.len()
                + r.user_prompt.len()
                + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                as u64,
            estimated: true,
        }))
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        assert!(
            r.system_prompt.len() + r.content.len() < 18_464,
            "reconciliation exceeded actual summary capacity"
        );
        let p: Value = serde_json::from_str(r.content).unwrap();
        self.seen.borrow_mut().push(p.clone());
        let reply = if p["operation"] == "reconcile_target" {
            json!({"target":"Preserve all supplied obligations","records":[],"signal":"done"})
        } else {
            json!({"target":format!("{}: {}",p["sourceTurnId"].as_str().unwrap(),"goal ".repeat(500)),"records":[{"action":"Inspect historical work","change":"concrete finding ".repeat(150)}],"signal":"done"})
        };
        Ok(SummaryResponse {
            content: reply.to_string(),
            finish_reason: "stop".into(),
            usage: None,
        })
    }
}
struct Fixture {
    _dir: tempfile::TempDir,
    store: ConversationStore,
    runtime: Runtime,
    seen: Rc<RefCell<Vec<Value>>>,
    id: ConversationId,
}
fn fixture(inputs: &[String], jobs: usize) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let sessions =
        SessionStore::new(dir.path(), ObservabilityConfig::load().unwrap().session).unwrap();
    let journal = store
        .stage_session(&sessions, None, None, chrono::Utc::now().fixed_offset())
        .unwrap();
    for input in inputs.iter().map(String::as_str).chain(["tail1", "tail2"]) {
        let turn = journal.start_turn(input).unwrap();
        journal.finish_turn(&turn, "succeeded").unwrap();
    }
    journal.activate().unwrap();
    let id = journal.id();
    drop(journal);
    let seen = Rc::new(RefCell::new(vec![]));
    let def=LocalAgentDefinition::from_toml(&format!("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nchunk_budget_percent=1\ncompact_budget_percent=100\nmax_summary_jobs={jobs}\nmax_retries_per_job=0")).unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Bounded { seen: seen.clone() }),
    ))]));
    Fixture {
        _dir: dir,
        store,
        runtime,
        seen,
        id,
    }
}
#[test]
fn target_reconciliation_handles_split_originals_and_large_aggregate_notes() {
    for inputs in [
        vec!["historical evidence ".repeat(2500)],
        vec![
            "source A ".repeat(700),
            "source B ".repeat(700),
            "source C ".repeat(700),
        ],
    ] {
        let Fixture {
            _dir,
            store,
            runtime,
            seen,
            id,
        } = fixture(&inputs, 64);
        ConversationService::new(&runtime, &store, 40)
            .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
            .unwrap();
        let view = store.compaction_view(&id).unwrap();
        assert_eq!(
            view.roots[0].source_item_ids.len(),
            inputs.len(),
            "all original items must be fully covered"
        );
        assert!(view.warnings.is_empty());
        assert!(
            seen.borrow()
                .iter()
                .filter(|p| p["operation"] == "reconcile_target")
                .count()
                > 1
        );
        assert_eq!(store.load(&id).unwrap().messages[0].content, inputs[0]);
    }
}
#[test]
fn bounded_target_folding_resumes_without_repeating_source_turns_or_accepted_windows() {
    let inputs = vec!["historical evidence ".repeat(2500)];
    let Fixture {
        _dir,
        store,
        runtime,
        seen,
        id,
    } = fixture(&inputs, 5);
    let service = ConversationService::new(&runtime, &store, 40);
    assert!(service
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .is_err());
    let source_calls = seen
        .borrow()
        .iter()
        .filter(|p| p["operation"] == "compact_records")
        .count();
    assert!(seen
        .borrow()
        .iter()
        .any(|p| p["operation"] == "reconcile_target"));
    let mut complete = false;
    for _ in 0..8 {
        if service
            .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
            .is_ok()
        {
            complete = true;
            break;
        }
    }
    assert!(
        complete,
        "bounded target folding made no progress across explicit operations"
    );
    let seen = seen.borrow();
    assert_eq!(
        seen.iter()
            .filter(|p| p["operation"] == "compact_records")
            .count(),
        source_calls
    );
    let mut windows = HashSet::new();
    for p in seen.iter().filter(|p| p["operation"] == "reconcile_target") {
        for source in p["sources"].as_array().unwrap() {
            assert!(
                windows.insert(source["itemId"].as_str().unwrap().to_owned()),
                "accepted target fragment was repeated"
            );
        }
    }
    assert_eq!(
        store.compaction_view(&id).unwrap().roots[0]
            .source_item_ids
            .len(),
        1
    );
    assert_eq!(store.load(&id).unwrap().messages[0].content, inputs[0]);
}
