use atlas_agentic::{
    conversations::ConversationStore, observability::ObservabilityConfig, sessions::SessionStore,
};
use serde_json::json;

#[test]
fn reasoning_is_model_history_without_becoming_a_display_message() {
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let sessions = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store
        .stage_session(&sessions, None, None, chrono::Utc::now().fixed_offset())
        .unwrap();
    let turn = journal.start_turn("fix parser").unwrap();
    journal.record(&turn,"model_reasoning",json!({"callId":"call-1","content":"Keep the old parser API; test the caller after editing."})).unwrap();
    journal
        .record(
            &turn,
            "assistant",
            json!({"content":"fixed","status":"succeeded"}),
        )
        .unwrap();
    journal.finish_turn(&turn, "succeeded").unwrap();
    journal.activate().unwrap();
    let history = journal.model_history(None).unwrap();
    assert!(history
        .iter()
        .any(|m| m.content.contains("Keep the old parser API")));
    let display = store.load(&journal.id()).unwrap();
    assert!(!display
        .messages
        .iter()
        .any(|m| m.content.contains("Keep the old parser API")));
    assert!(display.messages.iter().any(|m| m.content == "fixed"));
}

use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::ConversationService,
    models::{
        ModelLimits, ModelProvider, ModelRequest, ModelResponse, SummaryRequest, SummaryResponse,
        TokenEstimate,
    },
    tools::{Tool, ToolDefinition, ToolRegistry, ToolResult},
    Runtime,
};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

struct ThinkingProvider {
    replies: RefCell<VecDeque<ModelResponse>>,
    inputs: Rc<RefCell<Vec<String>>>,
    counts: Rc<RefCell<Vec<String>>>,
    summaries: Rc<RefCell<Vec<String>>>,
}
impl ModelProvider for ThinkingProvider {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        Ok("title".into())
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 200_000,
            max_output_tokens: 4096,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        let history = r
            .history
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.counts.borrow_mut().push(history.clone());
        Ok(Some(TokenEstimate {
            tokens: (history.len() + r.user_prompt.len() + r.system_prompt.len()) as u64,
            estimated: true,
        }))
    }
    fn stream_with_usage(
        &self,
        r: &ModelRequest,
        delta: &mut dyn FnMut(&str),
    ) -> Result<ModelResponse, String> {
        self.inputs.borrow_mut().push(
            r.history
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let response = self
            .replies
            .borrow_mut()
            .pop_front()
            .ok_or("unexpected inference")?;
        delta(&response.content);
        Ok(response)
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.summaries.borrow_mut().push(r.content.to_owned());
        Ok(SummaryResponse{content:json!({"target":"Keep parser API stable","records":[{"action":"Inspect parser","change":"Checked compatibility; no change applied"}],"signal":"done"}).to_string(),usage:None,finish_reason:"stop".into()})
    }
}
struct Probe;
impl Tool for Probe {
    fn name(&self) -> &str {
        "probe"
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "probe".into(),
            description: "Read test evidence".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    fn execute(&self, _: &serde_json::Value) -> Result<ToolResult, String> {
        Ok(ToolResult::text("parser evidence"))
    }
}
fn reply(content: &str, reasoning: &str) -> ModelResponse {
    ModelResponse {
        content: content.into(),
        reasoning: Some(reasoning.into()),
        usage: None,
    }
}
#[test]
fn accepted_reasoning_reaches_tool_continuation_token_count_restart_and_compaction() {
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let inputs = Rc::new(RefCell::new(vec![]));
    let counts = Rc::new(RefCell::new(vec![]));
    let summaries = Rc::new(RefCell::new(vec![]));
    let build = |replies: Vec<ModelResponse>| {
        let definition=LocalAgentDefinition::from_toml("name='test'\ndisplay_name='Test'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nrecent_exchanges=1\nmask_thinking_on_compact=false").unwrap();
        Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
            definition,
            Box::new(ThinkingProvider {
                replies: RefCell::new(replies.into()),
                inputs: inputs.clone(),
                counts: counts.clone(),
                summaries: summaries.clone(),
            }),
        ))]))
        .with_tools(ToolRegistry::new(vec![Box::new(Probe)]))
    };
    let runtime = build(vec![
        reply(
            r#"{"type":"tool_call","tool":"probe","args":{}}"#,
            "Preserve the parser API; inspect evidence before editing.",
        ),
        reply(
            r#"{"type":"final","content":"Inspected parser"}"#,
            "Evidence shows the caller must remain compatible.",
        ),
    ]);
    let mut visible = String::new();
    let first = ConversationService::new(&runtime, &store, 40)
        .ask("inspect parser", None, &mut |v| visible.push_str(v))
        .unwrap();
    assert!(first.failure.is_none(), "{:?}", first.failure);
    assert!(inputs.borrow()[1].contains("Preserve the parser API"));
    assert!(!inputs.borrow()[1].contains("Evidence shows the caller"));
    assert!(counts
        .borrow()
        .iter()
        .any(|v| v.contains("Preserve the parser API")));
    assert!(!visible.contains("Preserve the parser API"));
    assert!(!visible.contains("Evidence shows the caller"));
    assert!(!store
        .load(&first.metadata.id)
        .unwrap()
        .messages
        .iter()
        .any(|m| m.content.contains("Preserve the parser API")));
    drop(runtime);
    drop(store);
    let store = ConversationStore::at(data.path().into());
    let runtime = build(vec![reply(
        r#"{"type":"final","content":"Continued"}"#,
        "Compatibility remains required.",
    )]);
    let next = ConversationService::new(&runtime, &store, 40)
        .ask("continue", Some(&first.metadata.id), &mut |_| {})
        .unwrap();
    assert!(next.failure.is_none());
    let input = inputs.borrow().last().unwrap().clone();
    assert_eq!(input.matches("Preserve the parser API").count(), 1);
    assert_eq!(input.matches("Evidence shows the caller").count(), 1);
    store
        .append_turn(&first.metadata.id, "recent user", "recent answer")
        .unwrap();
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(
            &first.metadata.id,
            atlas_agentic::sessions::compaction::CompactionDepth::Deep,
            &mut |_| {},
            None,
        )
        .unwrap();
    assert!(
        summaries
            .borrow()
            .iter()
            .any(|v| v.contains("Preserve the parser API")),
        "reasoning must remain available to compaction"
    );
}

#[test]
fn invalid_reply_reasoning_is_not_accepted_into_history() {
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let inputs = Rc::new(RefCell::new(vec![]));
    let definition=LocalAgentDefinition::from_toml("name='test'\ndisplay_name='Test'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(ThinkingProvider {
            replies: RefCell::new(
                vec![
                    reply("{malformed", "Rejected reasoning marker"),
                    reply(
                        r#"{"type":"final","content":"valid"}"#,
                        "Accepted reasoning marker",
                    ),
                ]
                .into(),
            ),
            inputs: inputs.clone(),
            counts: Rc::default(),
            summaries: Rc::default(),
        }),
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Probe)]));
    let result = ConversationService::new(&runtime, &store, 40)
        .ask("task", None, &mut |_| {})
        .unwrap();
    assert!(result.failure.is_none());
    assert!(!inputs.borrow()[1].contains("Rejected reasoning marker"));
    let sessions = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store
        .stage_session(
            &sessions,
            Some(&result.metadata.id),
            None,
            chrono::Utc::now().fixed_offset(),
        )
        .unwrap();
    let history = journal
        .model_history(None)
        .unwrap()
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!history.contains("Rejected reasoning marker"));
    assert!(history.contains("Accepted reasoning marker"));
}

#[test]
fn direct_runtime_retains_reasoning_between_tool_calls_without_a_journal() {
    let inputs = Rc::new(RefCell::new(vec![]));
    let definition=LocalAgentDefinition::from_toml("name='test'\ndisplay_name='Test'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(ThinkingProvider {
            replies: RefCell::new(
                vec![
                    reply(
                        r#"{"type":"tool_call","tool":"probe","args":{}}"#,
                        "Direct runtime reasoning",
                    ),
                    reply(r#"{"type":"final","content":"done"}"#, ""),
                ]
                .into(),
            ),
            inputs: inputs.clone(),
            counts: Rc::default(),
            summaries: Rc::default(),
        }),
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Probe)]));
    assert_eq!(runtime.ask_stream("inspect", &mut |_| {}).unwrap(), "done");
    assert!(inputs.borrow()[1].contains("Direct runtime reasoning"));
}

#[test]
fn steering_or_stop_before_acceptance_discards_returned_reasoning() {
    struct Interrupting {
        inner: ThinkingProvider,
        control: atlas_agentic::turns::TurnControl,
        stop: bool,
        first: std::cell::Cell<bool>,
    }
    impl ModelProvider for Interrupting {
        fn complete(&self, r: &ModelRequest) -> Result<String, String> {
            self.inner.complete(r)
        }
        fn stream_with_usage(
            &self,
            r: &ModelRequest,
            delta: &mut dyn FnMut(&str),
        ) -> Result<ModelResponse, String> {
            let response = self.inner.stream_with_usage(r, delta)?;
            if self.first.replace(false) {
                if self.stop {
                    self.control.cancel();
                } else {
                    self.control.submit("steer", "inspect the new direction")?;
                }
            }
            Ok(response)
        }
    }
    for stop in [false, true] {
        let data = tempfile::tempdir().unwrap();
        let store = ConversationStore::at(data.path().into());
        let saved = store.create_turn("prior user", "prior answer").unwrap();
        let manager = atlas_agentic::turns::TurnManager::default();
        let lease = manager.begin("owner").unwrap();
        let inputs = Rc::new(RefCell::new(vec![]));
        let definition=LocalAgentDefinition::from_toml("name='test'\ndisplay_name='Test'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
        let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
            definition,
            Box::new(Interrupting {
                inner: ThinkingProvider {
                    replies: RefCell::new(
                        vec![
                            reply(
                                r#"{"type":"tool_call","tool":"probe","args":{}}"#,
                                "Discard old-direction reasoning",
                            ),
                            reply(
                                r#"{"type":"final","content":"new direction done"}"#,
                                "Retain new-direction reasoning",
                            ),
                        ]
                        .into(),
                    ),
                    inputs: inputs.clone(),
                    counts: Rc::default(),
                    summaries: Rc::default(),
                },
                control: lease.control(),
                stop,
                first: std::cell::Cell::new(true),
            }),
        ))]))
        .with_tools(ToolRegistry::new(vec![Box::new(Probe)]))
        .with_turn_control(lease.control());
        let result = ConversationService::new(&runtime, &store, 40).ask(
            "task",
            Some(&saved.id),
            &mut |_| {},
        );
        if !stop {
            assert!(result.unwrap().failure.is_none());
            assert_eq!(inputs.borrow().len(), 2);
            assert!(!inputs.borrow()[1].contains("Discard old-direction reasoning"));
        }
        let sessions =
            SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
        let journal = store
            .stage_session(
                &sessions,
                Some(&saved.id),
                None,
                chrono::Utc::now().fixed_offset(),
            )
            .unwrap();
        let reasoning = journal
            .events()
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "model_reasoning")
            .map(|e| e.data["content"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(!reasoning
            .iter()
            .any(|s| s.contains("Discard old-direction reasoning")));
        assert_eq!(reasoning.len(), if stop { 0 } else { 1 });
    }
}
