//! Event compaction uses the same saved session and never mutates its raw transcript.
use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{ModelProvider, ModelRequest, SummaryRequest, SummaryResponse},
    Runtime,
};
struct NoInference;
impl ModelProvider for NoInference {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        panic!("unknown-capacity operation must not invoke a model")
    }
    fn summarize(&self, _: &SummaryRequest) -> Result<SummaryResponse, String> {
        panic!("unknown-capacity operation must not summarize")
    }
}
#[test]
fn unknown_capacity_rejects_manual_before_mutation_or_inference() {
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let saved = store
        .create_turn("keep original input", "keep original answer")
        .unwrap();
    let before = store.load(&saved.id).unwrap();
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\nconversation_summary_prompt='summary'\n[memory]\nenabled=true").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(NoInference),
    ))]));
    let error = ConversationService::new(&runtime, &store, 1)
        .compact(&saved.id, &mut |_| panic!("no compact progress"))
        .unwrap_err();
    assert!(error.contains("capacity unknown"));
    assert_eq!(store.load(&saved.id).unwrap(), before);
    assert!(!data.path().join("memory").exists());
}
struct Budgeted(std::rc::Rc<std::cell::RefCell<Vec<String>>>);
impl ModelProvider for Budgeted {
    fn complete(&self, request: &ModelRequest) -> Result<String, String> {
        self.0.borrow_mut().push(format!("{:?}", request.history));
        Ok(r#"{"type":"final","content":"done"}"#.into())
    }
    fn model_limits(&self) -> Result<Option<atlas_agentic::models::ModelLimits>, String> {
        Ok(Some(atlas_agentic::models::ModelLimits {
            context_window: 16000,
            max_output_tokens: 2000,
        }))
    }
    fn estimate_request(
        &self,
        r: &ModelRequest,
    ) -> Result<Option<atlas_agentic::models::TokenEstimate>, String> {
        Ok(Some(atlas_agentic::models::TokenEstimate {
            tokens: (r.system_prompt.len()
                + r.user_prompt.len()
                + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                as u64,
            estimated: true,
        }))
    }
    fn summarize(&self, request: &SummaryRequest) -> Result<SummaryResponse, String> {
        let payload: serde_json::Value = serde_json::from_str(request.content).unwrap();
        let id = payload["sources"][0]["itemId"]
            .as_str()
            .or_else(|| payload["sources"][0]["sourceItemIds"][0].as_str())
            .unwrap();
        let mut references: Vec<_> = payload["sources"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| {
                s["summary"]["references"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .cloned()
            })
            .collect();
        if references.is_empty() {
            references.push(serde_json::json!(id));
        }
        let content=serde_json::json!({
            "intent":[{"text":"old goal","evidence":"reported","sources":[id]}],
            "constraints":[],"decisions":[],"actions":[],"verification":[],"unresolved":[],"remaining":[],
            "references":references,"requiredFactIds":payload["requiredFactIds"]
        }).to_string();
        Ok(SummaryResponse {
            content,
            usage: None,
            finish_reason: "stop".into(),
        })
    }
}
fn fixture(calls: std::rc::Rc<std::cell::RefCell<Vec<String>>>) -> Runtime {
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'").unwrap();
    Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Budgeted(calls)),
    ))]))
}
#[test]
fn manual_noop_preserves_v2_bytes_and_raw_exchange() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let saved = store.create_turn("small", "answer").unwrap();
    let sessions = atlas_agentic::sessions::SessionStore::new(
        dir.path(),
        atlas_agentic::observability::ObservabilityConfig::load()
            .unwrap()
            .session,
    )
    .unwrap();
    let path = sessions.find(&saved.id).unwrap().unwrap();
    let before = std::fs::read(&path).unwrap();
    let rt = fixture(Default::default());
    ConversationService::new(&rt, &store, 1)
        .compact(&saved.id, &mut |_| panic!("no progress for noop"))
        .unwrap();
    assert_eq!(before, std::fs::read(path).unwrap());
}
#[test]
fn manual_compaction_survives_restart_and_reduces_real_provider_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let old = "known-old-body ".repeat(480);
    let saved = store.create_turn(&old, "historical answer").unwrap();
    store
        .append_turn(&saved.id, "recent one", "answer one")
        .unwrap();
    store
        .append_turn(&saved.id, "recent two", "answer two")
        .unwrap();
    let calls = Default::default();
    let rt = fixture(std::rc::Rc::clone(&calls));
    let service = ConversationService::new(&rt, &store, 1);
    service.compact(&saved.id, &mut |_| {}).unwrap();
    assert_eq!(store.load(&saved.id).unwrap().messages[0].content, old);
    service
        .ask("continue", Some(&saved.id), &mut |_| {})
        .unwrap();
    let seen = calls.borrow();
    assert!(seen.iter().any(|h| h.contains("old goal")
        && h.contains("recent two")
        && !h.contains("known-old-body")));
}

#[test]
fn partial_event_policy_can_enable_auto_without_replacing_safety_defaults() {
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nauto_enabled=true").unwrap();
    assert!(def.event_compaction.auto_enabled);
    assert_eq!(def.event_compaction.recent_work_units, 2);
}
#[test]
fn corrupt_checkpoint_keeps_transcript_and_falls_back_to_verified_raw_context() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let old = "raw-old-source ".repeat(510);
    let saved = store.create_turn(&old, "old answer").unwrap();
    store.append_turn(&saved.id, "tail1", "a1").unwrap();
    store.append_turn(&saved.id, "tail2", "a2").unwrap();
    let calls = Default::default();
    let rt = fixture(std::rc::Rc::clone(&calls));
    ConversationService::new(&rt, &store, 4)
        .compact(&saved.id, &mut |_| {})
        .unwrap();
    let sessions = atlas_agentic::sessions::SessionStore::new(
        dir.path(),
        atlas_agentic::observability::ObservabilityConfig::load()
            .unwrap()
            .session,
    )
    .unwrap();
    let path = sessions.find(&saved.id).unwrap().unwrap();
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let e = doc["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|e| e["kind"] == "compaction_checkpoint")
        .unwrap();
    e["data"]["newNodes"][0]["summary"]["intent"][0]["text"] = serde_json::json!("forged summary");
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let view = store.compaction_view(&saved.id).unwrap();
    assert!(view.roots.is_empty());
    assert_eq!(view.warnings.len(), 1);
    assert_eq!(store.load(&saved.id).unwrap().messages[0].content, old);
    ConversationService::new(&rt, &store, 4)
        .ask("continue", Some(&saved.id), &mut |_| {})
        .unwrap();
    assert!(calls
        .borrow()
        .iter()
        .any(|h| h.contains("raw-old-source") && !h.contains("forged summary")));
}

struct Pages;
impl atlas_agentic::tools::Tool for Pages {
    fn name(&self) -> &str {
        "page"
    }
    fn definition(&self) -> atlas_agentic::tools::ToolDefinition {
        atlas_agentic::tools::ToolDefinition {
            name: "page".into(),
            description: "select evidence".into(),
            input_schema: serde_json::json!({"type":"object"}),
        }
    }
    fn execute(
        &self,
        args: &serde_json::Value,
    ) -> Result<atlas_agentic::tools::ToolResult, String> {
        Ok(atlas_agentic::tools::ToolResult::text(
            format!("page-{}-body ", args["page"]).repeat(250),
        ))
    }
}
struct LongTurn {
    chats: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    summaries: std::rc::Rc<std::cell::Cell<usize>>,
}
impl ModelProvider for LongTurn {
    fn model_limits(&self) -> Result<Option<atlas_agentic::models::ModelLimits>, String> {
        Ok(Some(atlas_agentic::models::ModelLimits {
            context_window: 24000,
            max_output_tokens: 1000,
        }))
    }
    fn estimate_request(
        &self,
        r: &ModelRequest,
    ) -> Result<Option<atlas_agentic::models::TokenEstimate>, String> {
        Ok(Some(atlas_agentic::models::TokenEstimate {
            tokens: (r.system_prompt.len()
                + r.user_prompt.len()
                + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                as u64,
            estimated: true,
        }))
    }
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        Ok("title".into())
    }
    fn stream(&self, r: &ModelRequest, delta: &mut dyn FnMut(&str)) -> Result<String, String> {
        let mut seen = self.chats.borrow_mut();
        seen.push(r.user_prompt.to_owned());
        let result = if seen.len() <= 7 {
            format!(
                r#"{{"type":"tool_call","tool":"page","args":{{"page":{}}}}}"#,
                seen.len()
            )
        } else {
            r#"{"type":"final","content":"done"}"#.to_string()
        };
        delta(&result);
        Ok(result)
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.summaries.set(self.summaries.get() + 1);
        Budgeted(Default::default()).summarize(r)
    }
}
#[test]
fn active_turn_compacts_old_observed_selected_output_inside_the_actual_continuation() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nauto_enabled=true\ntrigger_percent=52\ntarget_percent=35\nrecent_work_units=2").unwrap();
    let chats = std::rc::Rc::default();
    let summaries = std::rc::Rc::default();
    let rt = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(LongTurn {
            chats: std::rc::Rc::clone(&chats),
            summaries: std::rc::Rc::clone(&summaries),
        }),
    ))]))
    .with_tools(atlas_agentic::tools::ToolRegistry::new(vec![Box::new(
        Pages,
    )]));
    let result = ConversationService::new(&rt, &store, 1)
        .ask("read pages", None, &mut |_| {})
        .unwrap();
    assert_eq!(result.failure, None);
    assert!(summaries.get() > 0);
    let calls = chats.borrow();
    assert!(calls[1].contains("page-1-body"));
    assert!(calls.last().unwrap().contains("historical_atlas_summary"));
    assert!(!calls.last().unwrap().contains("page-1-body"));
    assert!(calls.last().unwrap().contains("page-7-body"));
    assert_eq!(store.load(&result.metadata.id).unwrap().messages.len(), 2);
    assert!(!store
        .compaction_view(&result.metadata.id)
        .unwrap()
        .roots
        .is_empty());
}
struct InputOnly;
impl ModelProvider for InputOnly {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        Err("inference should never start".into())
    }
    fn estimate_request(
        &self,
        _: &ModelRequest,
    ) -> Result<Option<atlas_agentic::models::TokenEstimate>, String> {
        Ok(Some(atlas_agentic::models::TokenEstimate {
            tokens: 100,
            estimated: false,
        }))
    }
    fn independent_token_limits(&self) -> Result<(Option<u64>, Option<u64>), String> {
        Ok((Some(50), Some(20)))
    }
}
#[test]
fn independent_input_limit_alone_rejects_oversized_chat_before_inference() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'").unwrap();
    let rt = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(InputOnly),
    ))]));
    let error = ConversationService::new(&rt, &store, 8)
        .ask("input", None, &mut |_| {})
        .unwrap_err();
    assert!(error.contains("exceeds model context"));
    assert!(store.list().unwrap().is_empty());
}
#[test]
fn deep_merges_three_adjacent_equal_level_nodes_and_reopens_only_the_parent() {
    use atlas_agentic::sessions::compaction::CompactionDepth;
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let saved = store.create_turn(&"old-a ".repeat(230), "aa").unwrap();
    for key in ["old-b", "old-c", "recent-one", "recent-two"] {
        store
            .append_turn(&saved.id, &key.repeat(180), "answer")
            .unwrap();
    }
    let rt = fixture(Default::default());
    ConversationService::new(&rt, &store, 4)
        .compact_depth_cancellable(&saved.id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let view = store.compaction_view(&saved.id).unwrap();
    assert_eq!(view.roots.len(), 1);
    assert_eq!(view.roots[0].level, 1);
    assert_eq!(view.roots[0].children.len(), 3);
    assert_eq!(view.roots[0].source_item_ids.len(), 6);
    assert!(view.warnings.is_empty());
}

struct FailingSummary {
    calls: std::rc::Rc<std::cell::Cell<usize>>,
    chat_calls: std::rc::Rc<std::cell::Cell<usize>>,
    valid: bool,
}
impl ModelProvider for FailingSummary {
    fn model_limits(&self) -> Result<Option<atlas_agentic::models::ModelLimits>, String> {
        Budgeted(Default::default()).model_limits()
    }
    fn estimate_request(
        &self,
        r: &ModelRequest,
    ) -> Result<Option<atlas_agentic::models::TokenEstimate>, String> {
        Budgeted(Default::default()).estimate_request(r)
    }
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        self.chat_calls.set(self.chat_calls.get() + 1);
        Err("transport failed".into())
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.calls.set(self.calls.get() + 1);
        if self.valid {
            Budgeted(Default::default()).summarize(r)
        } else {
            Err("transient summary".into())
        }
    }
    fn is_retryable_error(&self, e: &str) -> bool {
        e == "transient summary" || e == "transport failed"
    }
}
fn failure_fixture(
    valid: bool,
) -> (
    Runtime,
    std::rc::Rc<std::cell::Cell<usize>>,
    std::rc::Rc<std::cell::Cell<usize>>,
) {
    let calls = std::rc::Rc::default();
    let chat_calls = std::rc::Rc::default();
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nauto_enabled=true\ntrigger_percent=55\ntarget_percent=40").unwrap();
    let rt = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(FailingSummary {
            calls: std::rc::Rc::clone(&calls),
            chat_calls: std::rc::Rc::clone(&chat_calls),
            valid,
        }),
    ))]))
    .with_model_retry_policy(atlas_agentic::models::RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 0,
        max_delay_ms: 0,
        jitter_percent: 0,
    });
    (rt, calls, chat_calls)
}
#[test]
fn staged_successful_compaction_and_exhausted_chat_retries_leave_saved_bytes_unchanged() {
    for valid in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::at(dir.path().into());
        let saved = store
            .create_turn(&"previous body ".repeat(610), "old answer")
            .unwrap();
        store.append_turn(&saved.id, "tail1", "a").unwrap();
        store.append_turn(&saved.id, "tail2", "a").unwrap();
        let sessions = atlas_agentic::sessions::SessionStore::new(
            dir.path(),
            atlas_agentic::observability::ObservabilityConfig::load()
                .unwrap()
                .session,
        )
        .unwrap();
        let path = sessions.find(&saved.id).unwrap().unwrap();
        let before = std::fs::read(&path).unwrap();
        let (rt, calls, chat) = failure_fixture(valid);
        let err = ConversationService::new(&rt, &store, 4)
            .ask("continue", Some(&saved.id), &mut |_| {})
            .unwrap_err();
        assert!(err.contains("transport failed"));
        assert_eq!(chat.get(), 6);
        assert_eq!(calls.get(), if valid { 1 } else { 6 });
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}
#[test]
fn manual_summary_failure_persists_v3_failure_usage_and_preserves_root_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let saved = store
        .create_turn(&"previous body ".repeat(560), "answer")
        .unwrap();
    store.append_turn(&saved.id, "t1", "a").unwrap();
    store.append_turn(&saved.id, "t2", "a").unwrap();
    let (rt, calls, chat) = failure_fixture(false);
    let err = ConversationService::new(&rt, &store, 4)
        .compact(&saved.id, &mut |_| {})
        .unwrap_err();
    assert!(err.contains("transient summary"));
    assert_eq!(calls.get(), 6);
    assert_eq!(chat.get(), 0);
    let sessions = atlas_agentic::sessions::SessionStore::new(
        dir.path(),
        atlas_agentic::observability::ObservabilityConfig::load()
            .unwrap()
            .session,
    )
    .unwrap();
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(sessions.find(&saved.id).unwrap().unwrap()).unwrap())
            .unwrap();
    assert_eq!(doc["version"], 3);
    assert!(doc["metadata"]["activeTurn"].is_null());
    assert!(doc["metadata"]["contextCursor"]["preparedEvent"].is_null());
    let events = doc["events"].as_array().unwrap();
    let end = events.last().unwrap();
    assert_eq!(end["kind"], "compaction_finished");
    assert_eq!(end["data"]["status"], "failed");
    assert_eq!(
        end["data"]["usage"],
        serde_json::json!([null, null, null, null, null, null])
    );
    assert!(!events.iter().any(|e| e["kind"] == "compaction_checkpoint"));
}

#[test]
fn corrupt_derived_body_cannot_hide_raw_transcript_or_bypass_unknown_budget() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let old = "old evidence ".repeat(610);
    let saved = store.create_turn(&old, "answer").unwrap();
    store.append_turn(&saved.id, "tail one", "a").unwrap();
    store.append_turn(&saved.id, "tail two", "a").unwrap();
    let good = fixture(Default::default());
    ConversationService::new(&good, &store, 4)
        .compact(&saved.id, &mut |_| {})
        .unwrap();
    let sessions = atlas_agentic::sessions::SessionStore::new(
        dir.path(),
        atlas_agentic::observability::ObservabilityConfig::load()
            .unwrap()
            .session,
    )
    .unwrap();
    let path = sessions.find(&saved.id).unwrap().unwrap();
    let original: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'").unwrap();
    let unknown = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(NoInference),
    ))]));
    for mutation in [
        "missing trigger",
        "wrong operation",
        "invalid body",
        "broken source",
    ] {
        let mut altered = original.clone();
        let cp = altered["events"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| e["kind"] == "compaction_checkpoint")
            .unwrap();
        match mutation {
            "missing trigger" => {
                cp["data"].as_object_mut().unwrap().remove("trigger");
            }
            "wrong operation" => {
                cp["data"]["operationId"] = serde_json::json!("unrelated native operation")
            }
            "invalid body" => cp["data"] = serde_json::Value::Null,
            _ => cp["data"]["sourceDigest"] = serde_json::json!("invalid"),
        }
        let bytes = serde_json::to_vec(&altered).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(store.load(&saved.id).unwrap().messages[0].content, old);
        let view = store.compaction_view(&saved.id).unwrap();
        assert!(view.roots.is_empty(), "{mutation}");
        assert!(!view.warnings.is_empty(), "{mutation}");
        let error = ConversationService::new(&unknown, &store, 4)
            .ask("continue", Some(&saved.id), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("budget"), "{mutation}: {error}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    let mut invalid = original;
    let cp = invalid["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|e| e["kind"] == "compaction_checkpoint")
        .unwrap();
    cp["turnId"] = serde_json::json!("foreign maintenance");
    std::fs::write(path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(store.load(&saved.id).is_err());
}
#[test]
fn tiny_unproductive_turns_cannot_starve_larger_eligible_turns_or_discard_a_valid_deep_leaf() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let saved = store.create_turn("hi", "ok").unwrap();
    store
        .append_turn(&saved.id, &"large old artifact ".repeat(420), "saved")
        .unwrap();
    store
        .append_turn(&saved.id, "tiny trailing", "yes")
        .unwrap();
    store.append_turn(&saved.id, "recent one", "a").unwrap();
    store.append_turn(&saved.id, "recent two", "a").unwrap();
    let rt = fixture(Default::default());
    ConversationService::new(&rt, &store, 1)
        .compact_depth_cancellable(
            &saved.id,
            atlas_agentic::sessions::compaction::CompactionDepth::Deep,
            &mut |_| {},
            None,
        )
        .unwrap();
    let summary = store.compaction_view(&saved.id).unwrap();
    assert_eq!(summary.roots.len(), 1);
    assert!(summary.input_after.unwrap() < summary.input_before.unwrap());
}
