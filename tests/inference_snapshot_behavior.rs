use atlas_agentic::{
    agents::{Agent, AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationMessage, MessageRole},
    models::{ModelProvider, ModelRequest, RetryPolicy, TokenEstimate},
    permissions::{MissingAuthorizer, PermissionMode, ToolEvent},
    runtime::{
        context::{ContextPreparationRequest, PreparedContext, RuntimeContext},
        RuntimeAskCallbacks,
    },
    tools::{Tool, ToolDefinition, ToolRegistry, ToolResult},
    Runtime,
};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
struct Script {
    payloads: Rc<RefCell<Vec<(String, String)>>>,
}
impl ModelProvider for Script {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        unreachable!()
    }
    fn is_retryable_error(&self, error: &str) -> bool {
        error == "temporary"
    }
    fn estimate_request(&self, _: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        Ok(Some(TokenEstimate {
            tokens: 10,
            estimated: true,
        }))
    }
    fn stream(&self, r: &ModelRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.payloads
            .borrow_mut()
            .push((r.user_prompt.into(), r.history[0].content.clone()));
        let call = self.payloads.borrow().len();
        match call {
            1 => Err("temporary".into()),
            2 => Ok("malformed model response".into()),
            3 => Ok(r#"{"type":"tool_call","tool":"sample","args":{}}"#.into()),
            _ => Ok(r#"{"type":"final","content":"done"}"#.into()),
        }
    }
}
struct Sample;
impl Tool for Sample {
    fn name(&self) -> &str {
        "sample"
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "sample".into(),
            description: "read".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    fn execute(&self, _: &serde_json::Value) -> Result<ToolResult, String> {
        Ok(ToolResult::text("evidence"))
    }
}
struct ChangingSource {
    prepared: Rc<Cell<usize>>,
    selected: Option<String>,
}
impl RuntimeContext for ChangingSource {
    fn prepared_input(&self) -> Option<&str> {
        self.selected.as_deref()
    }
    fn prepare(
        &mut self,
        _: &dyn Agent,
        r: ContextPreparationRequest<'_>,
        _: &mut dyn FnMut(&ToolEvent),
    ) -> Result<PreparedContext, String> {
        let generation = self.prepared.get() + 1;
        self.prepared.set(generation);
        self.selected = Some(format!("CANONICAL:{}", r.input));
        let prepared = PreparedContext {
            history: vec![ConversationMessage {
                role: MessageRole::Assistant,
                content: format!("native-state-{generation}"),
                created_at: chrono::Utc::now(),
            }],
            memory_blocks: vec![],
            activity_context: String::new(),
            max_output_tokens: None,
        };
        Ok(prepared)
    }
}
fn exercise_snapshot() {
    let payloads = Rc::new(RefCell::new(vec![]));
    let count = Rc::new(Cell::new(0));
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(Script {
            payloads: payloads.clone(),
        }),
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Sample)]))
    .with_model_retry_policy(RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 0,
        max_delay_ms: 0,
        jitter_percent: 0,
    });
    let mut context = ChangingSource {
        prepared: count.clone(),
        selected: None,
    };
    let result = runtime
        .ask_stream_with_managed_context(
            "task",
            &mut context,
            PermissionMode::Ask,
            RuntimeAskCallbacks {
                authorizer: &MissingAuthorizer,
                on_delta: &mut |_| {},
                on_tool_event: &mut |_| {},
            },
        )
        .unwrap();
    assert_eq!(result, "done");
    let payloads = payloads.borrow();
    assert_eq!(
        payloads[0], payloads[1],
        "transport retry changed the selected payload"
    );
    assert_eq!(
        payloads[0].1, payloads[2].1,
        "protocol repair reprojected source history"
    );
    let repair: serde_json::Value = serde_json::from_str(&payloads[2].0).unwrap();
    assert_eq!(
        repair["pending_request"], payloads[0].0,
        "repair restored unselected raw input"
    );
    assert_eq!(payloads[3].1, "native-state-2");
    assert_eq!(count.get(), 2);
}

#[test]
fn transport_retry_and_protocol_repair_freeze_selected_history_until_a_valid_action() {
    exercise_snapshot()
}

fn session_runtime(provider: Box<dyn ModelProvider>) -> Runtime {
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\n[event_compaction]\nsafety_margin_tokens=20").unwrap();
    Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition, provider,
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Sample)]))
    .with_model_retry_policy(RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 0,
        max_delay_ms: 0,
        jitter_percent: 0,
    })
}
#[test]
fn session_protocol_repair_preserves_the_configured_hard_margin() {
    use atlas_agentic::{
        conversations::{ConversationService, ConversationStore},
        models::ModelLimits,
    };
    struct Provider(Rc<Cell<usize>>);
    impl ModelProvider for Provider {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            Ok("test title".into())
        }
        fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
            Ok(Some(ModelLimits {
                context_window: 100,
                max_output_tokens: 10,
            }))
        }
        fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
            Ok(Some(TokenEstimate {
                tokens: if r.user_prompt.contains("protocol_repair") {
                    85
                } else {
                    60
                },
                estimated: false,
            }))
        }
        fn stream(&self, _: &ModelRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
            self.0.set(self.0.get() + 1);
            Ok(if self.0.get() == 1 {
                "invalid reply"
            } else {
                r#"{"type":"final","content":"should not run"}"#
            }
            .into())
        }
    }
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let calls = Rc::new(Cell::new(0));
    let runtime = session_runtime(Box::new(Provider(calls.clone())));
    assert!(ConversationService::new(&runtime, &store, 40)
        .ask("task", None, &mut |_| {})
        .is_err());
    assert_eq!(calls.get(), 1, "repair crossed the session hard margin");
    assert!(store.list().unwrap().is_empty());
}
#[test]
fn service_cancellation_interrupts_a_cached_retry_token_count() {
    use atlas_agentic::conversations::{ConversationService, ConversationStore};
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        },
        time::{Duration, Instant},
    };
    struct Provider {
        counts: Cell<usize>,
        ready: mpsc::Sender<()>,
        interrupted: Arc<AtomicBool>,
    }
    impl ModelProvider for Provider {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            unreachable!()
        }
        fn is_retryable_error(&self, error: &str) -> bool {
            error == "temporary"
        }
        fn stream(&self, _: &ModelRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
            Err("temporary".into())
        }
        fn estimate_request_with_control(
            &self,
            _: &ModelRequest,
            interrupted: &dyn Fn() -> bool,
        ) -> Result<Option<TokenEstimate>, String> {
            self.counts.set(self.counts.get() + 1);
            if self.counts.get() == 1 {
                return Ok(Some(TokenEstimate {
                    tokens: 10,
                    estimated: true,
                }));
            }
            self.ready.send(()).unwrap();
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(1) {
                if interrupted() {
                    self.interrupted.store(true, Ordering::Relaxed);
                    return Err("count interrupted".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err("count stayed blocked".into())
        }
    }
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let cancelled = Arc::new(AtomicBool::new(false));
    let interrupted = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let worker_flag = cancelled.clone();
    let worker = std::thread::spawn(move || {
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        worker_flag.store(true, Ordering::Relaxed);
    });
    let runtime = session_runtime(Box::new(Provider {
        counts: Cell::new(0),
        ready: tx,
        interrupted: interrupted.clone(),
    }));
    assert!(ConversationService::new(&runtime, &store, 40)
        .with_cancellation(&cancelled)
        .ask("task", None, &mut |_| {})
        .is_err());
    worker.join().unwrap();
    assert!(
        interrupted.load(Ordering::Relaxed),
        "service cancellation did not reach cached count I/O"
    );
}
