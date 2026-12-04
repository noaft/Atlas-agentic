use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{ModelLimits, ModelProvider, ModelRequest, ModelResponse, TokenEstimate},
    tools::{Tool, ToolDefinition, ToolRegistry, ToolResult},
    Runtime,
};
use serde_json::json;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};
struct Provider {
    replies: RefCell<VecDeque<ModelResponse>>,
    inputs: Rc<RefCell<Vec<String>>>,
    counts: Rc<RefCell<Vec<String>>>,
}
fn input(r: &ModelRequest) -> String {
    r.history
        .iter()
        .map(|m| m.content.as_str())
        .chain(std::iter::once(r.user_prompt))
        .collect::<Vec<_>>()
        .join("\n")
}
impl ModelProvider for Provider {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        Ok("title".into())
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 200000,
            max_output_tokens: 4096,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        let text = input(r);
        self.counts.borrow_mut().push(text.clone());
        Ok(Some(TokenEstimate {
            tokens: text.len() as u64,
            estimated: true,
        }))
    }
    fn stream_with_usage(
        &self,
        r: &ModelRequest,
        d: &mut dyn FnMut(&str),
    ) -> Result<ModelResponse, String> {
        self.inputs.borrow_mut().push(input(r));
        let reply = self
            .replies
            .borrow_mut()
            .pop_front()
            .ok_or("unexpected call")?;
        d(&reply.content);
        Ok(reply)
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
            description: "Read fixture evidence".into(),
            input_schema: json!({"type":"object","properties":{"label":{"type":"string"}},"required":["label"]}),
        }
    }
    fn execute(&self, a: &serde_json::Value) -> Result<ToolResult, String> {
        let label = a["label"].as_str().unwrap();
        if label.ends_with("_ERR") {
            return Err(label.into());
        }
        Ok(ToolResult::text(if label.ends_with("_BOUNDED") {
            format!("{label} {}", "x".repeat(40000))
        } else {
            label.to_owned()
        }))
    }
}
fn reply(mut content: serde_json::Value, reasoning: &str) -> ModelResponse {
    let kind = content.as_object_mut().unwrap().remove("type").unwrap();
    let rest = content.to_string();
    ModelResponse {
        content: format!("{{\"type\":{kind},{}", &rest[1..]),
        reasoning: Some(reasoning.into()),
        usage: None,
    }
}
#[test]
fn latest_cycle_masks_consumed_thinking_and_tools_without_erasing_raw_history() {
    for (enabled, failed, bounded) in [
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let first = if bounded {
            "OUTPUT_FIRST_BOUNDED"
        } else if failed {
            "OUTPUT_FIRST_ERR"
        } else {
            "OUTPUT_FIRST"
        };
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::at(dir.path().into());
        let inputs = Rc::new(RefCell::new(vec![]));
        let counts = Rc::new(RefCell::new(vec![]));
        let definition=LocalAgentDefinition::from_toml(&format!("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nmask_previous_cycles={enabled}")).unwrap();
        let runtime=Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(definition,Box::new(Provider{replies:RefCell::new(vec![reply(json!({"type":"tool_call","tool":"probe","args":{"label":first}}),"THINK_FIRST"),reply(json!({"type":"tool_call","tool":"probe","args":{"label":"OUTPUT_SECOND"}}),"THINK_SECOND"),reply(json!({"type":"final","content":"done"}),"THINK_FINAL")].into()),inputs:inputs.clone(),counts:counts.clone()})))] )).with_tools(ToolRegistry::new(vec![Box::new(Probe)]));
        let result = ConversationService::new(&runtime, &store, 40)
            .ask("ORIGINAL_TASK", None, &mut |_| {})
            .unwrap_or_else(|e| panic!("{e}; inputs: {:?}", inputs.borrow()));
        assert!(result.failure.is_none(), "{:?}", result.failure);
        let seen = inputs.borrow();
        assert!(seen[1].contains("THINK_FIRST"));
        assert!(seen[1].contains("OUTPUT_FIRST"));
        assert!(seen[2].contains("THINK_SECOND"));
        assert!(seen[2].contains("OUTPUT_SECOND"));
        assert!(seen[2].contains("ORIGINAL_TASK"));
        assert_eq!(seen[2].contains("THINK_FIRST"), !enabled);
        assert_eq!(
            seen[2].contains("OUTPUT_FIRST"),
            !enabled || failed || bounded
        );
        assert!(
            counts.borrow().iter().any(|v| v == &seen[2]),
            "the exact selected context must be counted before inference"
        );
        let sessions = atlas_agentic::sessions::SessionStore::new(
            dir.path(),
            atlas_agentic::observability::ObservabilityConfig::default().session,
        )
        .unwrap();
        let journal = store
            .stage_session(
                &sessions,
                Some(&result.metadata.id),
                None,
                chrono::Utc::now().fixed_offset(),
            )
            .unwrap();
        let raw = journal.events().unwrap();
        let raw = serde_json::to_string(&raw).unwrap();
        assert!(raw.contains("THINK_FIRST"));
        assert!(raw.contains("OUTPUT_FIRST"));
        assert!(raw.contains("THINK_FINAL"));
    }
}

#[test]
fn rolling_mask_can_fit_history_without_invoking_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let sessions = atlas_agentic::sessions::SessionStore::new(
        dir.path(),
        atlas_agentic::observability::ObservabilityConfig::default().session,
    )
    .unwrap();
    let journal = store
        .stage_session(&sessions, None, None, chrono::Utc::now().fixed_offset())
        .unwrap();
    let id = journal.id();
    for n in 0..5 {
        let turn = journal
            .start_turn(if n == 0 {
                "PRESERVE_USER_REQUIREMENT"
            } else {
                ""
            })
            .unwrap();
        journal
            .record(
                &turn,
                "response_accepted",
                json!({"callId":format!("history-{n}")}),
            )
            .unwrap();
        journal.record(&turn,"model_reasoning",json!({"callId":format!("history-{n}"),"content":if n<4{"OLD_THINKING ".repeat(4000)}else{"LATEST_HISTORICAL_THINKING".into()}})).unwrap();
        journal
            .record(
                &turn,
                "tool_call",
                json!({"sequence":0,"tool":"probe","arguments":{}}),
            )
            .unwrap();
        journal.record(&turn,"tool_result",json!({"sequence":0,"tool":"probe","success":true,"summary":"read completed","details":if n<4{"OLD_OUTPUT ".repeat(5000)}else{"LATEST_HISTORICAL_OUTPUT".into()}})).unwrap();
        journal.finish_turn(&turn, "succeeded").unwrap();
    }
    journal.activate().unwrap();
    let raw = journal.model_history(None).unwrap();
    assert!(
        raw.iter().map(|m| m.content.len()).sum::<usize>() > 200000,
        "raw sizes: {:?}",
        raw.iter().map(|m| m.content.len()).collect::<Vec<_>>()
    );
    drop(journal);
    let inputs = Rc::new(RefCell::new(vec![]));
    let counts = Rc::new(RefCell::new(vec![]));
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nmask_previous_cycles=true").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(Provider {
            replies: RefCell::new(
                vec![reply(
                    json!({"type":"final","content":"done"}),
                    "NEW_REASONING",
                )]
                .into(),
            ),
            inputs: inputs.clone(),
            counts: counts.clone(),
        }),
    ))]));
    let result = ConversationService::new(&runtime, &store, 40)
        .ask("Continue", Some(&id), &mut |_| {})
        .unwrap();
    assert!(result.failure.is_none(), "{:?}", result.failure);
    let inputs = inputs.borrow();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].contains("PRESERVE_USER_REQUIREMENT"));
    assert!(inputs[0].contains("LATEST_HISTORICAL_THINKING"));
    assert!(inputs[0].contains("LATEST_HISTORICAL_OUTPUT"));
    assert!(!inputs[0].contains("OLD_THINKING"));
    assert!(!inputs[0].contains("OLD_OUTPUT"));
    assert!(inputs[0].len() < 10000);
    assert!(
        store.compaction_view(&id).unwrap().roots.is_empty(),
        "masking should not write a summary checkpoint"
    );
}
