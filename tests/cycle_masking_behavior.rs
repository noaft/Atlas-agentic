use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{
        ModelLimits, ModelProvider, ModelRequest, ModelResponse, SummaryRequest, SummaryResponse,
        TokenEstimate,
    },
    tools::{Tool, ToolDefinition, ToolRegistry, ToolResult},
    Runtime,
};
use serde_json::json;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};
struct Provider {
    replies: RefCell<VecDeque<ModelResponse>>,
    inputs: Rc<RefCell<Vec<String>>>,
    counts: Rc<RefCell<Vec<String>>>,
    summaries: Rc<RefCell<Vec<String>>>,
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
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.summaries.borrow_mut().push(r.content.into());
        Ok(SummaryResponse { content: json!({"target":"Preserve user goal", "records":[{"action":"Inspect fixture", "change":"Read tool evidence"}]}).to_string(), usage:None, finish_reason:"stop".into() })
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
fn normal_calls_keep_all_thinking_and_tools_until_compaction() {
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
        let definition=LocalAgentDefinition::from_toml(&format!("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nmask_thinking_on_compact={enabled}\nauto_enabled=true")).unwrap();
        let runtime=Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(definition,Box::new(Provider{replies:RefCell::new(vec![reply(json!({"type":"tool_call","tool":"probe","args":{"label":first}}),"THINK_FIRST"),reply(json!({"type":"tool_call","tool":"probe","args":{"label":"OUTPUT_SECOND"}}),"THINK_SECOND"),reply(json!({"type":"final","content":"done"}),"THINK_FINAL")].into()),inputs:inputs.clone(),counts:counts.clone(),summaries:Rc::new(RefCell::new(vec![]))})))] )).with_tools(ToolRegistry::new(vec![Box::new(Probe)]));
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
        assert!(seen[2].contains("THINK_FIRST"));
        assert!(seen[2].contains("OUTPUT_FIRST"));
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
fn compaction_masks_old_thinking_without_a_summary_call() {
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
    for n in 0..9 {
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
        journal.record(&turn,"model_reasoning",json!({"callId":format!("history-{n}"),"content":if n<8{"OLD_THINKING ".repeat(4000)}else{"LATEST_HISTORICAL_THINKING".into()}})).unwrap();
        journal
            .record(
                &turn,
                "tool_call",
                json!({"sequence":0,"tool":"probe","arguments":{}}),
            )
            .unwrap();
        journal.record(&turn,"tool_result",json!({"sequence":0,"tool":"probe","success":true,"summary":"read completed","details":if n<8{format!("TOOL_EVIDENCE_{n}")}else{"LATEST_HISTORICAL_OUTPUT".into()}})).unwrap();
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
    let summaries = Rc::new(RefCell::new(vec![]));
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nmask_thinking_on_compact=true\nauto_enabled=true").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(Provider {
            replies: RefCell::new(
                vec![
                    reply(json!({"type":"final","content":"done"}), "NEW_REASONING"),
                    reply(
                        json!({"type":"final","content":"done again"}),
                        "AFTER_RESTART",
                    ),
                ]
                .into(),
            ),
            inputs: inputs.clone(),
            counts: counts.clone(),
            summaries: summaries.clone(),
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
    assert!(inputs[0].contains("TOOL_EVIDENCE_0"));
    assert!(inputs[0].len() < 10000);
    assert!(summaries.borrow().is_empty());
    assert!(
        store.compaction_view(&id).unwrap().checkpoint_id.is_some(),
        "masking must publish a compact checkpoint rather than change ordinary selection"
    );
    drop(inputs);
    let result = ConversationService::new(&runtime, &store, 40)
        .ask("Next ordinary turn", Some(&id), &mut |_| {})
        .unwrap();
    assert!(result.failure.is_none());
    let journal = store
        .stage_session(
            &sessions,
            Some(&id),
            None,
            chrono::Utc::now().fixed_offset(),
        )
        .unwrap();
    let history = journal
        .model_history(None)
        .unwrap()
        .iter()
        .map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(history.contains("LATEST_HISTORICAL_THINKING"));
    assert!(history.contains("NEW_REASONING"));
    assert!(history.contains("AFTER_RESTART"));
    assert!(!history.contains("OLD_THINKING"));
    assert!(serde_json::to_string(&journal.events().unwrap())
        .unwrap()
        .contains("OLD_THINKING"));
    assert!(store.compaction_view(&id).unwrap().warnings.is_empty());
}

#[test]
fn deep_compact_discards_thinking_before_generation_and_preserves_latest_cycle() {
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
    for n in 0..3 {
        let turn = journal.start_turn("Preserve user goal").unwrap();
        journal
            .record(
                &turn,
                "response_accepted",
                json!({"callId":format!("c-{n}")}),
            )
            .unwrap();
        journal.record(&turn,"model_reasoning",json!({"callId":format!("c-{n}"),"content":if n<2 {"SECRET_OLD_THINKING ".repeat(300)}else{"LATEST_THINKING".into()}})).unwrap();
        journal
            .record(
                &turn,
                "tool_call",
                json!({"sequence":0,"tool":"probe","arguments":{}}),
            )
            .unwrap();
        journal.record(&turn,"tool_result",json!({"sequence":0,"tool":"probe","success":true,"summary":"read", "details":if n<2 {format!("OLD_TOOL_EVIDENCE_{n} {}", "evidence ".repeat(200))}else{"LATEST_TOOL_EVIDENCE".into()}})).unwrap();
        journal.finish_turn(&turn, "succeeded").unwrap();
    }
    journal.activate().unwrap();
    drop(journal);
    let summaries = Rc::new(RefCell::new(vec![]));
    let definition = LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nrecent_exchanges=0\nrecent_work_units=0\nmask_thinking_on_compact=true").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(Provider {
            replies: RefCell::new(VecDeque::new()),
            inputs: Rc::new(RefCell::new(vec![])),
            counts: Rc::new(RefCell::new(vec![])),
            summaries: summaries.clone(),
        }),
    ))]));
    ConversationService::new(&runtime, &store, 40)
        .compact_depth_cancellable(
            &id,
            atlas_agentic::sessions::compaction::CompactionDepth::Deep,
            &mut |_| {},
            None,
        )
        .unwrap();
    let summaries = summaries.borrow();
    assert!(!summaries.is_empty());
    let requests = summaries.join("\n");
    assert!(!requests.contains("SECRET_OLD_THINKING"));
    assert!(requests.contains("OLD_TOOL_EVIDENCE_0"));
    assert!(requests.contains("OLD_TOOL_EVIDENCE_1"));
    assert!(!requests.contains("LATEST_THINKING"));
    assert!(!requests.contains("LATEST_TOOL_EVIDENCE"));
    let journal = store
        .stage_session(
            &sessions,
            Some(&id),
            None,
            chrono::Utc::now().fixed_offset(),
        )
        .unwrap();
    let history = journal
        .model_history(None)
        .unwrap()
        .iter()
        .map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!history.contains("SECRET_OLD_THINKING"));
    assert!(history.contains("LATEST_THINKING"));
    assert!(history.contains("LATEST_TOOL_EVIDENCE"));
    assert!(serde_json::to_string(&journal.events().unwrap())
        .unwrap()
        .contains("SECRET_OLD_THINKING"));
    assert!(store.compaction_view(&id).unwrap().warnings.is_empty());
}

#[test]
fn active_turn_can_compact_thinking_when_all_old_tools_are_protected() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let summaries = Rc::new(RefCell::new(vec![]));
    let mut replies = VecDeque::new();
    for _ in 0..9 {
        replies.push_back(reply(
            json!({"type":"tool_call","tool":"probe","args":{"label":"PROTECTED_TOOL_ERR"}}),
            &"LARGE_ACTIVE_THINKING ".repeat(1500),
        ));
    }
    replies.push_back(reply(
        json!({"type":"final","content":"done"}),
        "FINAL_THINKING",
    ));
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nauto_enabled=true\nmask_thinking_on_compact=true\nrecent_work_units=32").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(Provider {
            replies: RefCell::new(replies),
            inputs: Rc::new(RefCell::new(vec![])),
            counts: Rc::new(RefCell::new(vec![])),
            summaries: summaries.clone(),
        }),
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Probe)]));
    let result = ConversationService::new(&runtime, &store, 40)
        .ask("Keep working", None, &mut |_| {})
        .unwrap();
    assert!(result.failure.is_none(), "{:?}", result.failure);
    assert!(store
        .compaction_view(&result.metadata.id)
        .unwrap()
        .checkpoint_id
        .is_some());
    assert!(summaries.borrow().is_empty());
}

#[test]
fn compaction_can_extend_an_existing_summary_of_the_latest_thinking() {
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
    let turn = journal.start_turn("Preserve user goal").unwrap();
    journal
        .record(
            &turn,
            "model_reasoning",
            json!({"callId":"legacy","content":"LEGACY_LATEST_THINKING ".repeat(400)}),
        )
        .unwrap();
    journal.finish_turn(&turn, "succeeded").unwrap();
    journal.activate().unwrap();
    drop(journal);
    let runtime = |mask| {
        let definition = LocalAgentDefinition::from_toml(&format!("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nrecent_exchanges=0\nrecent_work_units=0\nmask_thinking_on_compact={mask}")).unwrap();
        Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
            definition,
            Box::new(Provider {
                replies: RefCell::new(VecDeque::new()),
                inputs: Rc::new(RefCell::new(vec![])),
                counts: Rc::new(RefCell::new(vec![])),
                summaries: Rc::new(RefCell::new(vec![])),
            }),
        ))]))
    };
    let first = runtime(false);
    ConversationService::new(&first, &store, 40)
        .compact_depth_cancellable(
            &id,
            atlas_agentic::sessions::compaction::CompactionDepth::Deep,
            &mut |_| {},
            None,
        )
        .unwrap();
    let predecessor = store.compaction_view(&id).unwrap();
    assert!(!predecessor.roots.is_empty());
    let journal = store
        .stage_session(
            &sessions,
            Some(&id),
            None,
            chrono::Utc::now().fixed_offset(),
        )
        .unwrap();
    let turn = journal.start_turn("Read more evidence").unwrap();
    journal
        .record(
            &turn,
            "tool_call",
            json!({"sequence":0,"tool":"probe","arguments":{}}),
        )
        .unwrap();
    journal.record(&turn,"tool_result",json!({"sequence":0,"tool":"probe","success":true,"summary":"read","details":"NEW_TOOL_EVIDENCE ".repeat(500)})).unwrap();
    journal.finish_turn(&turn, "succeeded").unwrap();
    drop(journal);
    let second = runtime(true);
    ConversationService::new(&second, &store, 40)
        .compact_depth_cancellable(
            &id,
            atlas_agentic::sessions::compaction::CompactionDepth::Deep,
            &mut |_| {},
            None,
        )
        .unwrap();
    let next = store.compaction_view(&id).unwrap();
    assert_ne!(next.checkpoint_id, predecessor.checkpoint_id);
    assert!(next.warnings.is_empty());
    assert!(next.roots.iter().any(|n| n.id == predecessor.roots[0].id));
}
