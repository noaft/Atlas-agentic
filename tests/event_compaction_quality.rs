//! Deterministic retention probes. The fake summarizer extracts labelled evidence without access to the answer key.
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
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

const QUESTIONS: [(&str, &str); 6] = [
    ("latest requirement", "Amendment B: use the offline checker"),
    ("modified artifact", "src/session_writer.rs"),
    ("exact unresolved error", "E_FORMAT: two  spaces"),
    ("completed action", "built artifact digest 7f8a"),
    ("started outcome unknown", "its outcome is unknown"),
    ("next action", "Next: inspect archived results before retry"),
];
struct Extractive {
    calls: Rc<Cell<usize>>,
    input: Rc<Cell<usize>>,
    output: Rc<Cell<usize>>,
    joins: Rc<Cell<usize>>,
    chat_context: Rc<RefCell<String>>,
}
impl ModelProvider for Extractive {
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 40000,
            max_output_tokens: 4096,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        Ok(Some(TokenEstimate {
            estimated: true,
            tokens: (r.system_prompt.len()
                + r.user_prompt.len()
                + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                as u64,
        }))
    }
    fn complete(&self, r: &ModelRequest) -> Result<String, String> {
        let mut context = self.chat_context.borrow_mut();
        *context = r
            .history
            .iter()
            .map(|message| message.content.as_str())
            .chain(r.activity_context)
            .chain(std::iter::once(r.user_prompt))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(r#"{"type":"final","content":"Evidence reviewed"}"#.into())
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.calls.set(self.calls.get() + 1);
        self.input
            .set(self.input.get() + r.content.len() + r.system_prompt.len());
        let query: Value = serde_json::from_str(r.content).unwrap();
        let content = match query["operation"].as_str().unwrap() {
            "compact_records" => compact_records(&query),
            "reconcile_target" => reconcile_target(&query),
            "select_records" => {
                let records = query["records"].as_array().unwrap();
                if records.len() > 1 {
                    self.joins.set(self.joins.get() + 1);
                }
                select_records(&query, records)
            }
            other => panic!("unexpected operation {other}"),
        }
        .to_string();
        self.output.set(self.output.get() + content.len());
        Ok(SummaryResponse {
            content,
            usage: None,
            finish_reason: "stop".into(),
        })
    }
}

fn compact_records(query: &Value) -> Value {
    let sources = query["sources"].as_array().unwrap();
    let mut records = Vec::new();
    let mut target = query["previousTarget"].as_str().unwrap_or("").to_owned();
    for source in sources {
        if source["itemId"].is_string() {
            let body = source["message"]["content"].as_str().unwrap_or("");
            if source["message"]["role"] == "user" && !body.is_empty() {
                target = body.to_owned();
            }
            for line in body.lines() {
                if let Some((_, note)) = line.split_once("Evidence note: ") {
                    records
                        .push(json!({"action":"Inspect tagged historical evidence","change":note}));
                }
            }
        } else {
            let context = &source["summary"]["recordContext"];
            if let Some(child_target) = context["target"].as_str() {
                target = child_target.to_owned();
            }
            if let Some(child_records) = context["records"].as_array() {
                records.extend(child_records.iter().map(|record| {
                    json!({
                        "action": record["action"],
                        "change": record["change"],
                    })
                }));
            }
        }
    }
    if target.is_empty() {
        target = "Inspect historical evidence".into();
    }
    json!({"target":target,"records":records,"signal":"done"})
}

fn reconcile_target(query: &Value) -> Value {
    let mut target = query["previousTarget"].as_str().unwrap_or("").to_owned();
    for source in query["sources"].as_array().unwrap() {
        let report: Value =
            serde_json::from_str(source["message"]["content"].as_str().unwrap()).unwrap();
        if let Some(conversation) = report["conversation"].as_array() {
            for user in conversation {
                if let Some(text) = user.as_str() {
                    target = text.to_owned();
                }
            }
        }
        if target.is_empty() {
            target = report["summary"]["recordContext"]["target"]
                .as_str()
                .unwrap_or("Inspect historical evidence")
                .to_owned();
        }
    }
    json!({"target":target,"records":[],"signal":"done"})
}

fn select_records(query: &Value, records: &[Value]) -> Value {
    let ids = records
        .iter()
        .map(|record| record["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    let changes = records
        .iter()
        .flat_map(|record| record["change"].as_str().unwrap().lines())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join("\n");
    let mut reply = if records.len() > 1 {
        json!({"keep":[],"drop":[],"join":[{"ids":ids,"records":[{"action":"Inspect tagged historical evidence","change":changes}]}]})
    } else {
        json!({"keep":ids,"drop":[],"join":[]})
    };
    if query["rankingRound"] == true {
        reply["scores"] = json!(ids
            .into_iter()
            .map(|id| (id, 100))
            .collect::<BTreeMap<_, _>>());
    }
    reply
}

#[test]
fn record_compaction_and_join_preserve_evidence_in_the_next_provider_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let sessions =
        SessionStore::new(dir.path(), ObservabilityConfig::load().unwrap().session).unwrap();
    let time = chrono::Utc::now().fixed_offset();
    let journal = store.stage_session(&sessions, None, None, time).unwrap();
    let id = journal.id();
    for n in 0..9 {
        let t = journal
            .start_turn(&format!("Inspect original revision {n}"))
            .unwrap();
        let path = if n == 1 {
            "src/session_writer.rs"
        } else {
            "historical fixture file"
        };
        let verified = if n == 3 {
            "built artifact digest 7f8a"
        } else {
            "routine artifact"
        };
        journal
            .record(
                &t,
                "tool_call",
                json!({"sequence":0,"tool":"check","arguments":"{}"}),
            )
            .unwrap();
        journal.record(&t,"tool_result",json!({"sequence":0,"tool":"check","success":true,"summary":"check succeeded","details":format!("Evidence note: {path}\nEvidence note: {verified}\n{}","routine log line\n".repeat(90))})).unwrap();
        journal
            .record(
                &t,
                "assistant",
                json!({"content":"Examined evidence","status":"succeeded"}),
            )
            .unwrap();
        journal.finish_turn(&t, "succeeded").unwrap();
    }
    let t = journal
        .start_turn("Amendment B: use the offline checker")
        .unwrap();
    journal.record(&t,"tool_result",json!({"sequence":0,"tool":"format","success":false,"summary":"format failed","details":"E_FORMAT: two  spaces"})).unwrap();
    journal
        .record(&t, "tool_started", json!({"sequence":1,"tool":"archive"}))
        .unwrap();
    journal.finish_turn(&t, "failed").unwrap();
    let t = journal.start_turn("What remains?").unwrap();
    journal
        .record(
            &t,
            "assistant",
            json!({"content":"Next: inspect archived results before retry","status":"succeeded"}),
        )
        .unwrap();
    journal.finish_turn(&t, "succeeded").unwrap();
    journal.activate().unwrap();
    let raw = journal.model_history(None).unwrap();
    drop(journal);
    let masked = raw
        .iter()
        .map(|m| {
            if m.content.starts_with("[Historical Atlas activity]")
                && m.content.contains("(success=true)")
            {
                format!(
                    "{}\n[completed tool output omitted]",
                    m.content.lines().next().unwrap()
                )
            } else {
                m.content.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let raw = raw
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let calls = Rc::new(Cell::new(0));
    let input = Rc::new(Cell::new(0));
    let output = Rc::new(Cell::new(0));
    let joins = Rc::new(Cell::new(0));
    let chat_context = Rc::new(RefCell::new(String::new()));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\ncompact_budget_percent=1\nmask_thinking_on_compact=false").unwrap();
    let rt = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Extractive {
            calls: calls.clone(),
            input: input.clone(),
            output: output.clone(),
            joins: joins.clone(),
            chat_context: chat_context.clone(),
        }),
    ))]));
    let svc = ConversationService::new(&rt, &store, 3);

    svc.compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
        .unwrap();
    let view = store.compaction_view(&id).unwrap();
    assert!(
        view.roots
            .iter()
            .any(|node| !node.children.is_empty() && node.summary.record_context.is_some()),
        "expected published Join"
    );
    assert!(joins.get() > 0);
    let reply = svc
        .ask("Which evidence is available?", Some(&id), &mut |_| {})
        .unwrap();
    assert_eq!(reply.answer, "Evidence reviewed");
    let compact = chat_context.borrow();
    let score = |context: &str| QUESTIONS.map(|(_, answer)| context.contains(answer));
    assert_eq!(score(&raw), [true; 6]);
    assert_eq!(score(&masked), [true, false, true, false, true, true]);
    assert_eq!(score(&compact), [true; 6]);
    assert!(compact.len() < raw.len());
    assert!(calls.get() > joins.get());
    assert!(input.get() > 0 && output.get() > 0);
}
