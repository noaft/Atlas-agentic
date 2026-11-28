use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{ModelProvider, ModelRequest, RetryPolicy},
    tools::{Tool, ToolDefinition, ToolRegistry, ToolResult},
    Runtime,
};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
};
struct Script {
    replies: RefCell<VecDeque<Result<String, String>>>,
    contexts: Rc<RefCell<Vec<String>>>,
}
impl ModelProvider for Script {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        Ok("Test chat".into())
    }
    fn is_retryable_error(&self, e: &str) -> bool {
        e == "temporary network failure"
    }
    fn stream(&self, r: &ModelRequest, d: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.contexts.borrow_mut().push(format!(
            "{:?}\n{}\n{}",
            r.history,
            r.activity_context.unwrap_or_default(),
            r.user_prompt
        ));
        let result = self
            .replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected model request");
        if let Ok(t) = &result {
            d(t)
        }
        result
    }
}
struct Work(Rc<Cell<usize>>);
impl Tool for Work {
    fn name(&self) -> &str {
        "work"
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "work".into(),
            description: "Read evidence".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    fn execute(&self, _: &serde_json::Value) -> Result<ToolResult, String> {
        self.0.set(self.0.get() + 1);
        Err("file_missing_evidence".into())
    }
}
fn runtime(
    replies: Vec<Result<String, String>>,
    contexts: Rc<RefCell<Vec<String>>>,
    work: Rc<Cell<usize>>,
) -> Runtime {
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Script {
            replies: RefCell::new(replies.into()),
            contexts,
        }),
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Work(work))]))
    .with_model_retry_policy(RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 0,
        max_delay_ms: 0,
        jitter_percent: 0,
    })
}
#[test]
fn first_send_exhaustion_does_not_save_chat_or_failed_message() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let rt = runtime(
        (0..6)
            .map(|_| Err("temporary network failure".into()))
            .collect(),
        Rc::default(),
        Rc::default(),
    );
    assert!(ConversationService::new(&rt, &store, 40)
        .with_session_key("draft")
        .ask("unsent secret message", None, &mut |_| {})
        .is_err());
    assert!(store.list().unwrap().is_empty());
    fn inspect(path: &std::path::Path) {
        for entry in std::fs::read_dir(path).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                inspect(&p)
            } else if p.extension().is_some_and(|e| e == "json" || e == "jsonl") {
                panic!("initial failed send persisted data at {}", p.display());
            }
        }
    }
    inspect(dir.path());
}
#[test]
fn continuation_sees_failed_tool_and_exhausted_model_without_replaying_work() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let work = Rc::new(Cell::new(0));
    let mut replies = vec![Ok(r#"{"type":"tool_call","tool":"work","args":{}}"#.into())];
    replies.extend((0..6).map(|_| Err("temporary network failure".into())));
    let rt = runtime(replies, Rc::default(), work.clone());
    let failed = ConversationService::new(&rt, &store, 40)
        .with_session_key("draft")
        .ask("original task", None, &mut |_| {})
        .unwrap();
    assert!(failed.failure.is_some());
    assert_eq!(work.get(), 1);
    assert_eq!(store.list().unwrap().len(), 1);
    let contexts = Rc::new(RefCell::new(vec![]));
    let rt = runtime(
        vec![Ok(
            r#"{"type":"final","content":"Explained missing file"}"#.into()
        )],
        contexts.clone(),
        work.clone(),
    );
    let done = ConversationService::new(&rt, &store, 1)
        .ask("continue", Some(&failed.metadata.id), &mut |_| {})
        .unwrap();
    assert!(done.failure.is_none());
    let inputs = contexts.borrow();
    assert!(inputs[0].contains("original task"));
    assert!(inputs[0].contains("file_missing_evidence"));
    assert!(inputs[0].contains("temporary network failure"));
    assert_eq!(work.get(), 1);
    for name in [
        "conversations.json",
        "conversations",
        "activities",
        "memory",
    ] {
        assert!(
            !dir.path().join(name).exists(),
            "unexpected separate storage {name}"
        );
    }
}

#[test]
fn rebound_draft_cannot_execute_in_a_conflicting_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let store = ConversationStore::at(dir.path().join("data"));
    let work = Rc::new(Cell::new(0));
    let rt = runtime(
        vec![
            Ok(r#"{"type":"tool_call","tool":"work","args":{}}"#.into()),
            Err("permanent failure".into()),
        ],
        Rc::default(),
        work.clone(),
    );
    let saved = ConversationService::new(&rt, &store, 40)
        .with_session_key("draft")
        .ask_with_workspace("task", None, Some(&a), &mut |_| {})
        .unwrap();
    assert!(saved.failure.is_some());
    let before = store.load(&saved.metadata.id).unwrap();
    let contexts = Rc::new(RefCell::new(vec![]));
    let rt = runtime(vec![], contexts.clone(), work);
    let error = ConversationService::new(&rt, &store, 40)
        .with_session_key("draft")
        .ask_with_workspace("continue", None, Some(&b), &mut |_| {})
        .unwrap_err();
    assert!(error.contains("different starting folder"));
    assert!(contexts.borrow().is_empty());
    assert_eq!(store.load(&saved.metadata.id).unwrap(), before);
}

#[test]
fn delivery_failure_after_tool_retains_saved_identity_and_terminal_reason() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let work = Rc::new(Cell::new(0));
    let rt = runtime(
        vec![
            Ok(r#"{"type":"tool_call","tool":"work","args":{}}"#.into()),
            Ok(r#"{"type":"final","content":"answer"}"#.into()),
        ],
        Rc::default(),
        work.clone(),
    );
    let failed = ConversationService::new(&rt, &store, 40)
        .with_session_key("draft")
        .ask_with_fallible_sink("task", None, &mut |_| Err("receiver disappeared".into()))
        .unwrap();
    assert_eq!(failed.failure.as_deref(), Some("receiver disappeared"));
    assert_eq!(store.list().unwrap().len(), 1);
    assert_eq!(work.get(), 1);
    let contexts = Rc::new(RefCell::new(vec![]));
    let rt = runtime(
        vec![Ok(r#"{"type":"final","content":"done"}"#.into())],
        contexts.clone(),
        work,
    );
    ConversationService::new(&rt, &store, 40)
        .ask("continue", Some(&failed.metadata.id), &mut |_| {})
        .unwrap();
    assert!(contexts.borrow()[0].contains("receiver disappeared"));
}

#[test]
fn terminal_tool_quota_reason_is_preserved_for_the_next_model_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let work = Rc::new(Cell::new(0));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\nmax_tool_calls=1").unwrap();
    let rt = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Script {
            replies: RefCell::new(
                vec![
                    Ok(r#"{"type":"tool_call","tool":"work","args":{}}"#.into()),
                    Ok(r#"{"type":"tool_call","tool":"work","args":{}}"#.into()),
                ]
                .into(),
            ),
            contexts: Rc::default(),
        }),
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Work(work.clone()))]));
    let failed = ConversationService::new(&rt, &store, 40)
        .ask("task", None, &mut |_| {})
        .unwrap();
    assert!(failed.failure.as_deref().unwrap().contains("maximum"));
    assert_eq!(work.get(), 1);
    let contexts = Rc::new(RefCell::new(vec![]));
    let rt = runtime(
        vec![Ok(r#"{"type":"final","content":"done"}"#.into())],
        contexts.clone(),
        work,
    );
    ConversationService::new(&rt, &store, 40)
        .ask("continue", Some(&failed.metadata.id), &mut |_| {})
        .unwrap();
    assert!(contexts.borrow()[0].contains("maximum"));
}

#[test]
fn only_an_accepted_tool_continuation_observes_its_selected_evidence() {
    for accepted in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::at(dir.path().into());
        let contexts = Rc::new(RefCell::new(vec![]));
        let rt = runtime(
            vec![
                Ok(r#"{"type":"tool_call","tool":"work","args":{}}"#.into()),
                if accepted {
                    Ok(r#"{"type":"final","content":"understood"}"#.into())
                } else {
                    Err("permanent failure".into())
                },
            ],
            contexts.clone(),
            Rc::default(),
        );
        let result = ConversationService::new(&rt, &store, 1)
            .ask("inspect", None, &mut |_| {})
            .unwrap();
        let sessions = atlas_agentic::sessions::SessionStore::new(
            dir.path(),
            atlas_agentic::observability::ObservabilityConfig::load()
                .unwrap()
                .session,
        )
        .unwrap();
        let path = sessions.find(&result.metadata.id).unwrap().unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let events = doc["events"].as_array().unwrap();
        let evidence = events
            .iter()
            .find(|e| e["kind"] == "context_evidence")
            .expect("selected canonical evidence");
        let id = format!("{}:/output:v1", evidence["sequence"]);
        let output = evidence["data"]["output"].as_str().unwrap();
        assert!(contexts.borrow()[1].contains(output));
        let receipts: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "context_observed")
            .flat_map(|e| e["data"]["manifest"].as_array().unwrap())
            .filter(|r| r["itemId"] == id)
            .collect();
        assert_eq!(receipts.len(), usize::from(accepted));
        if accepted {
            use sha2::{Digest, Sha256};
            assert_eq!(
                receipts[0]["sha256"],
                format!("{:x}", Sha256::digest(output.as_bytes()))
            );
        }
    }
}

#[test]
fn failed_result_and_exact_error_remain_in_canonical_history_after_accepted_continuation() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let rt = runtime(
        vec![
            Ok(r#"{"type":"tool_call","tool":"work","args":{}}"#.into()),
            Ok(r#"{"type":"final","content":"acknowledged"}"#.into()),
        ],
        Default::default(),
        Default::default(),
    );
    let result = ConversationService::new(&rt, &store, 1)
        .ask("inspect", None, &mut |_| {})
        .unwrap();
    let sessions = atlas_agentic::sessions::SessionStore::new(
        dir.path(),
        atlas_agentic::observability::ObservabilityConfig::load()
            .unwrap()
            .session,
    )
    .unwrap();
    let journal = sessions
        .stage(
            Some(&result.metadata.id),
            None,
            chrono::Utc::now().fixed_offset(),
        )
        .unwrap();
    let history = journal.model_history(None).unwrap();
    assert!(history
        .iter()
        .any(|m| m.content.contains("file_missing_evidence")));
    assert!(history.iter().any(|m| m.content.contains("work failed")));
}

#[test]
fn literal_user_json_that_looks_like_a_live_envelope_is_delivered_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let contexts = Rc::default();
    let rt = runtime(
        vec![Ok(r#"{"type":"final","content":"ok"}"#.into())],
        Rc::clone(&contexts),
        Default::default(),
    );
    let input = r#"{ "type":"live_user_input", "original_user_request":"literal", "latest_user_messages":[], "continuation":"literal" }"#;
    ConversationService::new(&rt, &store, 4)
        .ask(input, None, &mut |_| {})
        .unwrap();
    assert!(contexts.borrow()[0].ends_with(input));
}
