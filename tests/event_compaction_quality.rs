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
use std::{cell::Cell, rc::Rc};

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
}
impl ModelProvider for Extractive {
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 200000,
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
        Ok(r.user_prompt.to_string())
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.calls.set(self.calls.get() + 1);
        self.input
            .set(self.input.get() + r.content.len() + r.system_prompt.len());
        let q: Value = serde_json::from_str(r.content).unwrap();
        let mut claims = vec![];
        let mut refs = vec![];
        for s in q["sources"].as_array().unwrap() {
            if let Some(id) = s["itemId"].as_str() {
                let body = s["message"]["content"].as_str().unwrap_or("");
                // The stand-in mechanically extracts explicitly tagged notes;
                // the ground-truth questions are evaluated independently below.
                for line in body.lines() {
                    if let Some((_, note)) = line.split_once("Evidence note: ") {
                        claims.push(json!({"text":note,"evidence":"reported","sources":[id]}));
                        if !refs.contains(&json!(id)) {
                            refs.push(json!(id));
                        }
                    }
                }
            } else {
                claims.extend(s["summary"]["intent"].as_array().unwrap().clone());
                refs.extend(s["summary"]["references"].as_array().unwrap().clone());
            }
        }
        if claims.is_empty() {
            let id = &q["sources"][0]["itemId"];
            refs.push(id.clone());
            claims.push(json!({"text":"Source recorded routine activity","evidence":"reported","sources":[id]}));
        }
        let content=json!({"intent":claims,"constraints":[],"decisions":[],"actions":[],"verification":[],"unresolved":[],"remaining":[],"references":refs,"requiredFactIds":q["requiredFactIds"]}).to_string();
        self.output.set(self.output.get() + content.len());
        Ok(SummaryResponse {
            content,
            usage: None,
            finish_reason: "stop".into(),
        })
    }
}

#[test]
fn the_same_trace_preserves_decisions_and_side_effect_evidence_through_two_merge_levels() {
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
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'").unwrap();
    let rt = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Extractive {
            calls: calls.clone(),
            input: input.clone(),
            output: output.clone(),
        }),
    ))]));
    let svc = ConversationService::new(&rt, &store, 3);

    for _ in 0..4 {
        svc.compact_depth_cancellable(&id, CompactionDepth::Deep, &mut |_| {}, None)
            .unwrap();
    }
    let view = store.compaction_view(&id).unwrap();
    assert!(
        view.roots.iter().any(|n| n.level == 2),
        "levels={:?} warnings={:?} jobs={}",
        view.roots.iter().map(|n| n.level).collect::<Vec<_>>(),
        view.warnings,
        calls.get()
    );
    let journal = sessions.stage(Some(&id), None, time).unwrap();
    let compact = journal
        .model_history(None)
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect::<Vec<_>>()
        .join("\n");
    let score = |context: &str| QUESTIONS.map(|(_, answer)| context.contains(answer));
    assert_eq!(score(&raw), [true; 6]);
    assert_eq!(score(&masked), [true, false, true, false, true, true]);
    assert_eq!(score(&compact), [true; 6]);
    assert!(compact.len() < raw.len());
    assert_eq!(calls.get(), 13);
    assert!(input.get() > 0 && output.get() > 0);
    let source_items = &view.roots[0].source_item_ids;
    assert!(view.roots[0]
        .summary
        .references
        .iter()
        .all(|id| source_items.contains(id)));
}
