use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{
        ModelLimits, ModelProvider, ModelRequest, SummaryRequest, SummaryResponse, TokenEstimate,
    },
    observability::ObservabilityConfig,
    sessions::{compaction::CompactionDepth, SessionStore},
    Runtime,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
struct Turns {
    seen: Rc<RefCell<Vec<Value>>>,
    batches: Rc<RefCell<Vec<Vec<String>>>>,
    fail_b_once: Cell<bool>,
}
impl ModelProvider for Turns {
    fn model_source(&self) -> Option<atlas_agentic::settings::ModelSource> {
        Some(
            atlas_agentic::settings::providers::source_for(
                atlas_agentic::settings::ProviderId::Deepseek,
                "https://fixture.invalid",
            )
            .unwrap(),
        )
    }
    fn summarize_batch_with_control(
        &self,
        requests: &[SummaryRequest<'_>],
        stop: &dyn Fn() -> bool,
    ) -> Vec<Result<SummaryResponse, String>> {
        self.batches.borrow_mut().push(
            requests
                .iter()
                .map(|r| {
                    serde_json::from_str::<Value>(r.content).unwrap()["sourceTurnId"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect(),
        );
        requests
            .iter()
            .map(|r| self.summarize_with_control(r, stop))
            .collect()
    }

    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        panic!("no chat")
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 200_000,
            max_output_tokens: 4096,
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
        let p: Value = serde_json::from_str(r.content).unwrap();
        self.seen.borrow_mut().push(p.clone());
        let reply = if p["operation"] == "reconcile_target" {
            let text = p.to_string();
            assert!(text.contains("Keep API stable") && text.contains("Add login UI"));
            json!({"target":"Keep API stable; Add login UI","records":[],"signal":"done"})
        } else {
            let text = p["sources"][0]["message"]["content"].as_str().unwrap();
            let label = &text[..1];
            if label == "B" && self.fail_b_once.replace(false) {
                return Err("B failed once".into());
            }
            let accepted = p["accepted"]["records"].as_array().map_or(0, Vec::len);
            json!({"target":if label=="A"{"Keep API stable"}else if label=="C"{"Add login UI"}else{"Maintain authentication"},"records":[{"action":format!("Inspect {label}"),"change":format!("Concrete change {label} page {accepted}")}],"signal":if label=="B"&&accepted==0{"continue"}else{"done"}})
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
    batches: Rc<RefCell<Vec<Vec<String>>>>,
    id: atlas_agentic::conversations::ConversationId,
}
fn fixture(fail_b_once: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let sessions =
        SessionStore::new(dir.path(), ObservabilityConfig::load().unwrap().session).unwrap();
    let journal = store
        .stage_session(&sessions, None, None, chrono::Utc::now().fixed_offset())
        .unwrap();
    for label in ["A", "B", "C", "tail1", "tail2"] {
        let turn = journal
            .start_turn(&format!("{label}: {}", "historical evidence ".repeat(400)))
            .unwrap();
        journal.finish_turn(&turn, "succeeded").unwrap();
    }
    journal.activate().unwrap();
    let id = journal.id();
    drop(journal);
    let seen = Rc::new(RefCell::new(vec![]));
    let batches = Rc::new(RefCell::new(vec![]));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nchunk_budget_percent=1\nmax_retries_per_job=0").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Turns {
            seen: seen.clone(),
            batches: batches.clone(),
            fail_b_once: Cell::new(fail_b_once),
        }),
    ))]));
    Fixture {
        _dir: dir,
        store,
        runtime,
        seen,
        batches,
        id,
    }
}
#[test]
fn sends_each_ready_source_turn_before_requeueing_a_continuation() {
    let Fixture {
        _dir,
        store,
        runtime,
        seen,
        batches,
        id,
    } = fixture(false);
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let seen = seen.borrow();
    let calls = seen
        .iter()
        .filter(|p| p["operation"] == "compact_records")
        .collect::<Vec<_>>();
    let order = calls
        .iter()
        .map(|p| p["sources"][0]["message"]["content"].as_str().unwrap()[..1].to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        ["A", "B", "C", "B"],
        "one outbound round must visit all ready source turns before continuing B"
    );
    assert_ne!(calls[0]["sourceTurnId"], calls[1]["sourceTurnId"]);
    assert_eq!(calls[1]["sourceTurnId"], calls[3]["sourceTurnId"]);
    assert_eq!(calls[3]["requestIndex"], 2);
    assert_eq!(calls[3]["sources"], calls[1]["sources"]);
    assert_eq!(calls[3]["accepted"]["records"].as_array().unwrap().len(), 1);
    let groups = batches.borrow();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].len(), 3);
    assert_eq!(groups[1].len(), 1);
    assert_eq!(groups[1][0], groups[0][1]);
    let view = store.compaction_view(&id).unwrap();
    let context = view.roots[0].summary.record_context.as_ref().unwrap();
    assert!(context.target.contains("Keep API stable") && context.target.contains("Add login UI"));
    assert_eq!(context.records.len(), 4);
    assert!(context.records[0].change.contains("A"));
    assert!(context.records[1].change.contains("B"));
    assert!(context.records[2].change.contains("B"));
    assert!(context.records[3].change.contains("C"));
}

#[test]
fn failed_turn_keeps_successful_siblings_and_resumes_without_resending_done_turns() {
    let Fixture {
        _dir,
        store,
        runtime,
        seen,
        batches,
        id,
    } = fixture(true);
    let service = ConversationService::new(&runtime, &store, 40);
    service
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    assert_eq!(batches.borrow()[0].len(), 3);
    assert_eq!(
        store.compaction_view(&id).unwrap().roots[0]
            .source_item_ids
            .len(),
        1
    );
    let c_id = seen
        .borrow()
        .iter()
        .find(|p| {
            p["operation"] == "compact_records"
                && p["sources"][0]["message"]["content"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("C:"))
        })
        .unwrap()["sourceTurnId"]
        .clone();
    service
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let seen = seen.borrow();
    let calls = seen
        .iter()
        .filter(|p| p["operation"] == "compact_records")
        .collect::<Vec<_>>();
    let order = calls
        .iter()
        .map(|p| p["sources"][0]["message"]["content"].as_str().unwrap()[..1].to_owned())
        .collect::<Vec<_>>();
    assert_eq!(order, ["A", "B", "C", "B", "B"]);
    assert_eq!(
        calls.iter().filter(|p| p["sourceTurnId"] == c_id).count(),
        1
    );
    let view = store.compaction_view(&id).unwrap();
    assert_eq!(
        view.roots
            .iter()
            .flat_map(|n| &n.summary.record_context.as_ref().unwrap().records)
            .count(),
        4
    );
    assert!(view
        .roots
        .last()
        .unwrap()
        .summary
        .record_context
        .as_ref()
        .unwrap()
        .target
        .contains("Keep API stable"));
}
