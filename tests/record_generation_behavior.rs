use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{
        ModelLimits, ModelProvider, ModelRequest, SummaryRequest, SummaryResponse, TokenEstimate,
    },
    sessions::compaction::CompactionDepth,
    Runtime,
};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

struct Pages {
    replies: RefCell<VecDeque<SummaryResponse>>,
    seen: Rc<RefCell<Vec<Value>>>,
    source: Option<atlas_agentic::settings::ModelSource>,
    evict: Option<(
        ConversationStore,
        atlas_agentic::conversations::ConversationId,
    )>,
}
impl ModelProvider for Pages {
    fn model_source(&self) -> Option<atlas_agentic::settings::ModelSource> {
        self.source.clone()
    }
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        panic!("no chat during compaction")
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
        self.seen
            .borrow_mut()
            .push(serde_json::from_str(r.content).unwrap());
        if let Some((store, id)) = &self.evict {
            if self.seen.borrow().len() == 1 {
                store.discard_compaction_draft(id)?;
            }
        }
        self.replies
            .borrow_mut()
            .pop_front()
            .ok_or_else(|| "unexpected generation call".into())
    }
}
fn page(change: Option<&str>, signal: &str) -> SummaryResponse {
    SummaryResponse { content: json!({"target":"Keep authentication correct","records":change.map(|v|vec![json!({"action":"Inspect authentication","change":v})]).unwrap_or_default(),"signal":signal}).to_string(), finish_reason: "stop".into(), usage: None }
}
fn fixture(
    replies: Vec<SummaryResponse>,
    retries: usize,
) -> (
    tempfile::TempDir,
    ConversationStore,
    Runtime,
    Rc<RefCell<Vec<Value>>>,
    atlas_agentic::conversations::ConversationId,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let saved = store
        .create_turn(&"old work ".repeat(1000), &"historical answer ".repeat(200))
        .unwrap();
    store
        .append_turn(&saved.id, "recent one", "answer")
        .unwrap();
    store
        .append_turn(&saved.id, "recent two", "answer")
        .unwrap();
    let seen = Rc::new(RefCell::new(vec![]));
    let runtime = runtime_for(
        replies,
        seen.clone(),
        retries,
        12,
        Some("https://fixture.invalid"),
    );
    (dir, store, runtime, seen, saved.id)
}
fn runtime_for(
    replies: Vec<SummaryResponse>,
    seen: Rc<RefCell<Vec<Value>>>,
    retries: usize,
    jobs: usize,
    source: Option<&str>,
) -> Runtime {
    runtime_with_eviction(replies, seen, retries, jobs, source, None, 100)
}
fn runtime_with_eviction(
    replies: Vec<SummaryResponse>,
    seen: Rc<RefCell<Vec<Value>>>,
    retries: usize,
    jobs: usize,
    source: Option<&str>,
    evict: Option<(
        ConversationStore,
        atlas_agentic::conversations::ConversationId,
    )>,
    chunk: usize,
) -> Runtime {
    let def = LocalAgentDefinition::from_toml(&format!("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nchunk_budget_percent={chunk}\nrequest_batch_size=1\nmax_retries_per_job={retries}\nmax_summary_jobs={jobs}")).unwrap();
    Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Pages {
            replies: RefCell::new(replies.into()),
            seen,
            evict,
            source: source.map(|url| {
                atlas_agentic::settings::providers::source_for(
                    atlas_agentic::settings::ProviderId::Deepseek,
                    url,
                )
                .unwrap()
            }),
        }),
    ))]))
}
#[test]
fn source_turn_continues_and_accepts_final_records_before_done() {
    let (_dir, store, runtime, seen, id) = fixture(
        vec![
            page(Some("Changed auth.rs"), "continue"),
            page(Some("Changed login.ts"), "continue"),
            page(Some("Test still fails"), "done"),
        ],
        0,
    );
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let calls = seen.borrow();
    assert_eq!(calls.len(), 3);
    for (i, call) in calls.iter().enumerate() {
        assert_eq!(call["sources"], calls[0]["sources"]);
        assert_eq!(call["requestIndex"], i + 1);
        assert_eq!(call["accepted"]["records"].as_array().unwrap().len(), i);
        assert!(call["accepted"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("id").is_none()));
    }
    let view = store.compaction_view(&id).unwrap();
    let context = view.roots[0].summary.record_context.as_ref().unwrap();
    assert_eq!(
        context
            .records
            .iter()
            .map(|r| r.change.as_str())
            .collect::<Vec<_>>(),
        ["Changed auth.rs", "Changed login.ts", "Test still fails"]
    );
    assert_eq!(view.roots[0].source_item_ids.len(), 2);
}
#[test]
fn truncated_continuation_retries_same_sources_and_receipts() {
    let truncated = SummaryResponse {
        content: "{\"records\":[".into(),
        finish_reason: "length".into(),
        usage: None,
    };
    let (_dir, store, runtime, seen, id) = fixture(
        vec![
            page(Some("Changed auth.rs"), "continue"),
            truncated,
            page(Some("Test still fails"), "done"),
        ],
        1,
    );
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let calls = seen.borrow();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1]["sources"], calls[2]["sources"]);
    assert_eq!(calls[1]["accepted"], calls[2]["accepted"]);
    assert_eq!(calls[1]["requestIndex"], calls[2]["requestIndex"]);
    assert!(calls[2]["retryFeedback"].is_string());
    assert_eq!(
        store.compaction_view(&id).unwrap().roots[0]
            .summary
            .record_context
            .as_ref()
            .unwrap()
            .records
            .len(),
        2
    );
}
#[test]
fn duplicate_only_continue_cannot_publish_partial_coverage() {
    let (_dir, store, runtime, seen, id) = fixture(
        vec![
            page(Some("Changed auth.rs"), "continue"),
            page(Some("Changed auth.rs"), "continue"),
        ],
        0,
    );
    let before = store.load(&id).unwrap().messages;
    assert!(ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .is_err());
    assert_eq!(seen.borrow().len(), 2);
    assert!(store.compaction_view(&id).unwrap().checkpoint_id.is_none());
    assert_eq!(store.load(&id).unwrap().messages, before);
}
#[test]
fn empty_done_closes_previously_accepted_records() {
    let (_dir, store, runtime, seen, id) = fixture(
        vec![
            page(Some("Changed auth.rs"), "continue"),
            page(None, "done"),
        ],
        0,
    );
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    assert_eq!(seen.borrow().len(), 2);
    assert_eq!(
        store.compaction_view(&id).unwrap().roots[0]
            .summary
            .record_context
            .as_ref()
            .unwrap()
            .records
            .len(),
        1
    );
}

#[test]
fn incomplete_source_turn_resumes_from_conversation_owned_ram_on_explicit_request() {
    let (_dir, store, _, seen, id) = fixture(vec![], 0);
    let runtime = runtime_for(
        vec![
            page(Some("Changed auth.rs"), "continue"),
            page(Some("Changed login.ts"), "continue"),
            page(Some("Test still fails"), "done"),
        ],
        seen.clone(),
        0,
        2,
        Some("https://fixture.invalid"),
    );
    let service = ConversationService::new(&runtime, &store, 40);
    assert!(service
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .is_err());
    assert_eq!(seen.borrow().len(), 2);
    assert!(store.compaction_view(&id).unwrap().checkpoint_id.is_none());
    service
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let calls = seen.borrow();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2]["requestIndex"], 3);
    assert_eq!(calls[2]["accepted"]["records"].as_array().unwrap().len(), 2);
    assert_eq!(
        store.compaction_view(&id).unwrap().roots[0]
            .summary
            .record_context
            .as_ref()
            .unwrap()
            .records
            .len(),
        3
    );
}
#[test]
fn stop_provider_change_or_restart_invalidates_pending_receipts() {
    for reason in [
        "stop", "provider", "restart", "unknown", "sources", "settings",
    ] {
        let (_dir, store, _, seen, id) = fixture(vec![], 0);
        let old_source = if reason == "unknown" {
            None
        } else {
            Some("https://fixture.invalid")
        };
        let runtime = runtime_for(
            vec![
                page(Some("Changed auth.rs"), "continue"),
                page(Some("Changed login.ts"), "continue"),
            ],
            seen.clone(),
            0,
            2,
            old_source,
        );
        assert!(ConversationService::new(&runtime, &store, 40)
            .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
            .is_err());
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        if reason == "stop" {
            assert!(ConversationService::new(&runtime, &store, 40)
                .compact_depth_cancellable(
                    &id,
                    CompactionDepth::Deep,
                    &mut |_| {},
                    Some(&cancelled)
                )
                .is_err());
        }
        if reason == "sources" {
            store
                .append_turn(&id, "new source event", "new answer")
                .unwrap();
        }
        let resumed = if reason == "restart" {
            ConversationStore::at(store.data_root().into())
        } else {
            store.clone()
        };
        let next_source = if reason == "provider" {
            Some("https://other.invalid")
        } else {
            old_source
        };
        let next = runtime_for(
            vec![page(Some("Fresh complete summary"), "done")],
            seen.clone(),
            0,
            if reason == "settings" { 3 } else { 2 },
            next_source,
        );
        ConversationService::new(&next, &resumed, 40)
            .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
            .unwrap();
        assert_eq!(seen.borrow()[2]["requestIndex"], 1, "{reason}");
        assert_eq!(
            seen.borrow()[2]["accepted"]["records"],
            json!([]),
            "{reason}"
        );
    }
}

#[test]
fn eviction_during_generation_cannot_resurrect_an_incomplete_draft() {
    let (_dir, store, _, seen, id) = fixture(vec![], 0);
    let runtime = runtime_with_eviction(
        vec![
            page(Some("First record"), "continue"),
            page(Some("Second record"), "continue"),
        ],
        seen.clone(),
        0,
        2,
        Some("https://fixture.invalid"),
        Some((store.clone(), id.clone())),
        100,
    );
    assert!(ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .is_err());
    let next = runtime_for(
        vec![page(Some("Fresh summary"), "done")],
        seen.clone(),
        0,
        2,
        Some("https://fixture.invalid"),
    );
    ConversationService::new(&next, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    assert_eq!(seen.borrow()[2]["requestIndex"], 1);
    assert_eq!(seen.borrow()[2]["accepted"]["records"], json!([]));
}
#[test]
fn endless_new_records_stop_at_the_configured_continuation_limit() {
    let replies = (0..10)
        .map(|i| page(Some(&format!("distinct change {i}")), "continue"))
        .collect();
    let (_dir, store, runtime, seen, id) = fixture(replies, 0);
    assert!(ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .is_err());
    assert_eq!(seen.borrow().len(), 5);
    assert!(store.compaction_view(&id).unwrap().checkpoint_id.is_none());
}
#[test]
fn records_on_done_are_deduplicated_without_losing_distinct_changes() {
    let last=SummaryResponse {content:json!({"target":"goal","records":[{"action":"Inspect authentication","change":"Changed auth.rs"},{"action":"Inspect authentication","change":"Changed login.ts"},{"action":"Inspect authentication","change":"Changed login.ts"}],"signal":"done"}).to_string(),finish_reason:"stop".into(),usage:None};
    let (_dir, store, runtime, _, id) =
        fixture(vec![page(Some("Changed auth.rs"), "continue"), last], 0);
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let view = store.compaction_view(&id).unwrap();
    assert_eq!(
        view.roots[0]
            .summary
            .record_context
            .as_ref()
            .unwrap()
            .records
            .len(),
        2
    );
}

#[test]
fn publishing_completed_prefix_preserves_later_source_turn_receipts() {
    let (_dir, store, _, seen, id) = fixture(vec![], 0);
    let runtime = runtime_with_eviction(
        vec![
            page(Some("Completed first batch"), "done"),
            page(Some("Partial second batch"), "continue"),
            page(Some("Final second batch"), "done"),
        ],
        seen.clone(),
        0,
        2,
        Some("https://fixture.invalid"),
        None,
        1,
    );
    let service = ConversationService::new(&runtime, &store, 40);
    service
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    assert_eq!(seen.borrow().len(), 2);
    assert_eq!(store.compaction_view(&id).unwrap().roots.len(), 1);
    service
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let calls = seen.borrow();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1]["sources"], calls[2]["sources"]);
    assert_eq!(calls[2]["requestIndex"], 2);
    assert_eq!(calls[2]["accepted"]["records"].as_array().unwrap().len(), 1);
    let view = store.compaction_view(&id).unwrap();
    assert_eq!(
        view.roots
            .iter()
            .flat_map(|n| n.summary.record_context.as_ref().unwrap().records.iter())
            .count(),
        3
    );
}

#[test]
fn missing_signal_is_repaired_without_accepting_that_turns_records() {
    let missing = SummaryResponse {
        content: json!({"target":"goal","records":[{"action":"unaccepted","change":"must not enter the checkpoint"}]}).to_string(),
        finish_reason:"stop".into(),usage:None,
    };
    let (_dir, store, runtime, seen, id) = fixture(
        vec![missing, page(Some("Validated final record"), "done")],
        1,
    );
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let calls = seen.borrow();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["sources"], calls[1]["sources"]);
    assert_eq!(calls[1]["accepted"]["records"], json!([]));
    assert!(calls[1]["retryFeedback"].is_string());
    let view = store.compaction_view(&id).unwrap();
    let records = &view.roots[0]
        .summary
        .record_context
        .as_ref()
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].change, "Validated final record");
}
