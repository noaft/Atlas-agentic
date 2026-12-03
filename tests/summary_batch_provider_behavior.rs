use atlas_agentic::{
    agents::LocalAgentDefinition,
    models::{
        deepseek::{DeepSeekConfig, DeepSeekProvider},
        ModelProvider, SummaryRequest,
    },
    settings::AtlasSettings,
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
fn provider(kind: &str, url: String) -> Box<dyn ModelProvider> {
    if kind == "deepseek" {
        return Box::new(DeepSeekProvider::new(DeepSeekConfig {
            api_key: "fixture".into(),
            base_url: url,
            model: "fixture-model".into(),
        }));
    }
    let mut settings = serde_json::to_value(AtlasSettings::default()).unwrap();
    settings["selectedProvider"] = json!(kind);
    settings["providers"] =
        json!({kind:{"apiKey":"fixture","baseUrl":url,"model":"fixture-model"}});
    let settings: AtlasSettings = serde_json::from_value(settings).unwrap();
    let effective = settings.resolve_with(|_| None).unwrap();
    let def=LocalAgentDefinition::from_toml(&format!("name='fake'\ndisplay_name='Fake'\nmodel_provider='{kind}'\nmodel='fixture-model'\nsystem_prompt='sys'\nconversation_title_prompt='title'")).unwrap();
    atlas_agentic::models::provider_from_definition_with_settings(&def, &effective).unwrap()
}
#[test]
fn summary_batches_send_independent_requests_before_waiting_and_keep_result_order() {
    for kind in ["deepseek", "openai-compatible"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server = thread::spawn(move || {
            let mut clients = vec![];
            let start = Instant::now();
            while clients.len() < 2 && start.elapsed() < Duration::from_secs(5) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut reader = BufReader::new(&mut stream);
                        let mut length = 0;
                        loop {
                            let mut line = String::new();
                            reader.read_line(&mut line).unwrap();
                            if line == "\r\n" {
                                break;
                            }
                            if let Some(n) =
                                line.to_ascii_lowercase().strip_prefix("content-length:")
                            {
                                length = n.trim().parse().unwrap();
                            }
                        }
                        let mut bytes = vec![0; length];
                        reader.read_exact(&mut bytes).unwrap();
                        drop(reader);
                        let body: Value = serde_json::from_slice(&bytes).unwrap();
                        let source = body["messages"].as_array().unwrap().last().unwrap()
                            ["content"]
                            .as_str()
                            .unwrap()
                            .to_owned();
                        clients.push((stream, source));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            let concurrent = clients.len() == 2;
            for (mut stream, source) in clients.into_iter().rev() {
                let body =
                    json!({"choices":[{"message":{"content":source},"finish_reason":"stop"}]})
                        .to_string();
                let status = if concurrent {
                    "200 OK"
                } else {
                    "500 Internal Server Error"
                };
                write!(stream,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
            concurrent
        });
        let model = provider(kind, url);
        let marker = std::cell::Cell::new(false);
        let replies = model.summarize_batch_with_control(
            &[
                SummaryRequest {
                    system_prompt: "summary",
                    content: "first",
                    max_output_tokens: 256,
                },
                SummaryRequest {
                    system_prompt: "summary",
                    content: "second",
                    max_output_tokens: 256,
                },
            ],
            &|| marker.get(),
        );
        assert!(server.join().unwrap(), "{kind} sent requests sequentially");
        assert_eq!(replies.len(), 2);
        let mut replies = replies.into_iter();
        assert_eq!(replies.next().unwrap().unwrap().content, "first");
        assert_eq!(replies.next().unwrap().unwrap().content, "second");
    }
}

#[test]
fn cancellation_drops_all_active_summary_requests_before_returning() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let ready = Arc::new(AtomicBool::new(false));
    let server_ready = ready.clone();
    let server = thread::spawn(move || {
        let mut clients = vec![];
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            drop(reader);
            clients.push(stream);
        }
        server_ready.store(true, Ordering::SeqCst);
        for mut stream in clients {
            let mut byte = [0];
            assert_eq!(
                stream.read(&mut byte).unwrap(),
                0,
                "request connection survived cancellation"
            );
        }
    });
    let model = provider("deepseek", url);
    let polls = std::cell::Cell::new(0);
    let replies = model.summarize_batch_with_control(
        &[
            SummaryRequest {
                system_prompt: "sys",
                content: "A",
                max_output_tokens: 100,
            },
            SummaryRequest {
                system_prompt: "sys",
                content: "B",
                max_output_tokens: 100,
            },
        ],
        &|| {
            polls.set(polls.get() + 1);
            ready.load(Ordering::SeqCst)
        },
    );
    assert_eq!(replies.len(), 2);
    assert!(replies
        .iter()
        .all(|r| r.as_ref().is_err_and(|e| e.contains("interrupted"))));
    server.join().unwrap();
}
