use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    models::{ModelProvider, ModelRequest, RetryPolicy},
    permissions::{MissingAuthorizer, PermissionMode, ToolEvent},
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
    calls: Rc<Cell<usize>>,
    partial: bool,
}
impl ModelProvider for Script {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        unreachable!()
    }
    fn is_retryable_error(&self, error: &str) -> bool {
        error == "temporary network failure"
    }
    fn stream(&self, _: &ModelRequest, delta: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.calls.set(self.calls.get() + 1);
        let reply = self
            .replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected model call");
        if self.partial && reply.is_err() {
            delta("discard this partial");
        }
        if let Ok(text) = &reply {
            delta(text);
        }
        reply
    }
}
fn runtime(replies: Vec<Result<String, String>>, partial: bool) -> (Runtime, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0));
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(Script {
            replies: RefCell::new(replies.into()),
            calls: calls.clone(),
            partial,
        }),
    ))]))
    .with_model_retry_policy(RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 0,
        max_delay_ms: 0,
        jitter_percent: 0,
    });
    (runtime, calls)
}
#[test]
fn transient_model_errors_allow_five_retries_then_stop() {
    let (runtime, calls) = runtime(
        (0..6)
            .map(|_| Err("temporary network failure".into()))
            .collect(),
        false,
    );
    assert!(runtime.ask_stream("hello", &mut |_| {}).is_err());
    assert_eq!(calls.get(), 6);
}
#[test]
fn permanent_model_error_is_not_retried() {
    let (runtime, calls) = runtime(vec![Err("invalid API key".into())], false);
    assert!(runtime.ask_stream("hello", &mut |_| {}).is_err());
    assert_eq!(calls.get(), 1);
}
#[test]
fn streamed_failed_attempt_is_reset_before_retry() {
    let (runtime, calls) = runtime(
        vec![
            Err("temporary network failure".into()),
            Ok("complete answer".into()),
        ],
        true,
    );
    let mut resets = 0;
    let mut displayed = String::new();
    let answer = runtime
        .ask_stream_with_history_and_authorization(
            "hello",
            &[],
            PermissionMode::Ask,
            &MissingAuthorizer,
            &mut |text| displayed.push_str(text),
            &mut |event| {
                if matches!(event, ToolEvent::ResponseReset) {
                    resets += 1;
                }
            },
        )
        .unwrap();
    assert_eq!(answer, "complete answer");
    assert_eq!(calls.get(), 2);
    assert_eq!(resets, 1);
}
struct Counter(Rc<Cell<usize>>);
impl Tool for Counter {
    fn name(&self) -> &str {
        "counter"
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "counter".into(),
            description: "Read evidence".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    fn execute(&self, _: &serde_json::Value) -> Result<ToolResult, String> {
        self.0.set(self.0.get() + 1);
        Ok(ToolResult::text("evidence"))
    }
}
#[test]
fn retrying_continuation_does_not_execute_completed_tool_again() {
    let (runtime, calls) = runtime(
        vec![
            Ok(r#"{"type":"tool_call","tool":"counter","args":{}}"#.into()),
            Err("temporary network failure".into()),
            Ok(r#"{"type":"final","content":"done"}"#.into()),
        ],
        false,
    );
    let executions = Rc::new(Cell::new(0));
    let runtime = runtime.with_tools(ToolRegistry::new(vec![Box::new(Counter(
        executions.clone(),
    ))]));
    assert_eq!(runtime.ask_stream("hello", &mut |_| {}).unwrap(), "done");
    assert_eq!(executions.get(), 1);
    assert_eq!(calls.get(), 3);
}

#[test]
fn retry_budget_is_fresh_after_each_accepted_model_reply() {
    let mut replies = vec![
        Err("temporary network failure".into()),
        Ok(r#"{"type":"tool_call","tool":"counter","args":{}}"#.into()),
    ];
    replies.extend((0..5).map(|_| Err("temporary network failure".into())));
    replies.push(Ok(r#"{"type":"final","content":"done"}"#.into()));
    let (runtime, calls) = runtime(replies, false);
    let executions = Rc::new(Cell::new(0));
    let runtime = runtime.with_tools(ToolRegistry::new(vec![Box::new(Counter(
        executions.clone(),
    ))]));
    assert_eq!(runtime.ask_stream("hello", &mut |_| {}).unwrap(), "done");
    assert_eq!(executions.get(), 1);
    assert_eq!(calls.get(), 8);
}

#[test]
fn malformed_protocol_cannot_retry_forever_by_default() {
    let (runtime, calls) = runtime(
        (0..6).map(|_| Ok("invalid protocol".into())).collect(),
        false,
    );
    let runtime = runtime.with_tools(ToolRegistry::new(vec![Box::new(Counter(Rc::new(
        Cell::new(0),
    )))]));
    assert!(runtime.ask_stream("hello", &mut |_| {}).is_err());
    assert_eq!(calls.get(), 6);
}

#[test]
fn stopping_during_a_failed_call_cancels_retry_without_waiting() {
    struct CancelProvider {
        control: atlas_agentic::turns::TurnControl,
        calls: Rc<Cell<usize>>,
    }
    impl ModelProvider for CancelProvider {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            unreachable!()
        }
        fn is_retryable_error(&self, _: &str) -> bool {
            true
        }
        fn stream(&self, _: &ModelRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
            self.calls.set(self.calls.get() + 1);
            self.control.cancel();
            Err("temporary network failure".into())
        }
    }
    let turns = atlas_agentic::turns::TurnManager::default();
    let lease = turns.begin("chat").unwrap();
    let calls = Rc::new(Cell::new(0));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(CancelProvider {
            control: lease.control(),
            calls: calls.clone(),
        }),
    ))]))
    .with_turn_control(lease.control())
    .with_model_retry_policy(RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 8000,
        max_delay_ms: 8000,
        jitter_percent: 0,
    });
    let started = std::time::Instant::now();
    assert!(runtime.ask_stream("hello", &mut |_| {}).is_err());
    assert_eq!(calls.get(), 1);
    assert!(started.elapsed() < std::time::Duration::from_millis(500));
}

#[test]
fn truncated_http_stream_retries_and_replaces_partial_output() {
    use atlas_agentic::models::deepseek::{DeepSeekConfig, DeepSeekProvider};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for attempt in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut line = String::new();
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            let body = if attempt == 0 {
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"
            } else {
                "data: {\"choices\":[{\"delta\":{\"content\":\"complete\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            };
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len()+if attempt==0{100}else{0},body).unwrap();
            socket.flush().unwrap();
            if attempt == 0 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    });
    let provider = DeepSeekProvider::new(DeepSeekConfig {
        api_key: "fake-test-key".into(),
        base_url: endpoint,
        model: "fake".into(),
    })
    .with_limits(Some(atlas_agentic::models::ModelLimits {
        context_window: 1_000_000,
        max_output_tokens: 4096,
    }));
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='deepseek'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(provider),
    ))]))
    .with_model_retry_policy(RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 0,
        max_delay_ms: 0,
        jitter_percent: 0,
    });
    let displayed = RefCell::new(String::new());
    let deltas = RefCell::new(Vec::new());
    let mut resets = 0;
    let answer = runtime
        .ask_stream_with_history_and_authorization(
            "hello",
            &[],
            PermissionMode::Ask,
            &MissingAuthorizer,
            &mut |delta| {
                deltas.borrow_mut().push(delta.to_owned());
                displayed.borrow_mut().push_str(delta);
            },
            &mut |event| {
                if matches!(event, ToolEvent::ResponseReset) {
                    resets += 1;
                    displayed.borrow_mut().clear();
                }
            },
        )
        .unwrap();
    server.join().unwrap();
    assert_eq!(answer, "complete");
    assert_eq!(*displayed.borrow(), "complete");
    assert_eq!(resets, 1, "observed deltas: {:?}", deltas.borrow());
}

#[test]
fn steering_protocol_repair_keeps_identical_input_during_transport_retry() {
    struct Steered {
        calls: RefCell<Vec<String>>,
    }
    impl ModelProvider for Steered {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            unreachable!()
        }
        fn is_retryable_error(&self, e: &str) -> bool {
            e == "temporary network failure"
        }
        fn stream(&self, r: &ModelRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
            let mut calls = self.calls.borrow_mut();
            calls.push(r.user_prompt.to_owned());
            match calls.len() {
                1 => Ok("invalid protocol".into()),
                2 => Err("temporary network failure".into()),
                3 => {
                    assert_eq!(
                        calls[1], calls[2],
                        "retry must not nest the live input envelope"
                    );
                    Ok(r#"{"type":"final","content":"done"}"#.into())
                }
                _ => panic!("unexpected retry"),
            }
        }
    }
    let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let turns = atlas_agentic::turns::TurnManager::default();
    let lease = turns.begin("chat").unwrap();
    lease
        .control()
        .submit("input-1", "additional instruction")
        .unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        definition,
        Box::new(Steered {
            calls: RefCell::new(vec![]),
        }),
    ))]))
    .with_tools(ToolRegistry::new(vec![Box::new(Counter(Rc::default()))]))
    .with_turn_control(lease.control())
    .with_model_retry_policy(RetryPolicy {
        max_retries: 5,
        initial_delay_ms: 0,
        max_delay_ms: 0,
        jitter_percent: 0,
    });
    assert_eq!(runtime.ask_stream("original", &mut |_| {}).unwrap(), "done");
}
