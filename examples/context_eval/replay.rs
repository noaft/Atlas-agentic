use super::{save, Factory};
use atlas_agentic::{
    conversations::{ConversationService, ConversationStore},
    models::{ModelProvider, SummaryRequest},
    observability::ObservabilityConfig,
    sessions::SessionStore,
};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Instant};

pub fn identifier(value: &Value) -> Result<&str, String> {
    value["id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 100
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .ok_or("Invalid evaluation case ID".into())
}
fn score(case: &Value, answers: &Value) -> Value {
    let scores = case["questions"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, ground)| {
            let a = answers[id].as_str().unwrap_or("").trim().trim_matches('`');
            let a = if id.ends_with("file") {
                a.strip_prefix("/testbed/").unwrap_or(a)
            } else {
                a
            };
            let expected = ground["expected"].as_str().unwrap();
            let correct = if ground["match"] == "contains" {
                a.to_lowercase().contains(&expected.to_lowercase())
            } else {
                a == expected
            };
            (id.clone(), json!(correct))
        })
        .collect::<serde_json::Map<_, _>>();
    json!({"score":scores.values().filter(|v|v==&&json!(true)).count(),"total":scores.len(),"scores":scores,"answers":answers})
}
pub fn run(factory: &Factory, case: &Value, root: &Path) -> Result<Value, String> {
    let id = identifier(case)?;
    let turns = case["turns"].as_array().ok_or("Missing frozen turns")?;
    let questions = case["questions"]
        .as_object()
        .filter(|q| !q.is_empty())
        .ok_or("Missing questions")?;
    for q in questions.values() {
        if !q["question"].is_string()
            || !q["expected"].is_string()
            || !matches!(q["match"].as_str(), Some("contains" | "exact"))
        {
            return Err("Invalid question schema".into());
        }
    }
    let dir = root.join(format!("replay-{id}"));
    fs::create_dir(&dir).map_err(|_| "Cannot create fresh replay session")?;
    let store = ConversationStore::at(dir.clone());
    let sessions = SessionStore::new(&dir, ObservabilityConfig::default().session)?;
    let journal = store.stage_session(&sessions, None, None, chrono::Utc::now().fixed_offset())?;
    let conversation = journal.id();
    let mut reasoning_bytes = 0;
    let mut reasoning_events = 0;
    for (index, source) in turns.iter().enumerate() {
        let turn = journal.start_turn(if index == 0 {
            case["problem"]
                .as_str()
                .ok_or("Missing problem statement")?
        } else {
            ""
        })?;
        if let Some(reasoning) = source["assistant"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            reasoning_bytes += reasoning.len();
            reasoning_events += 1;
            journal.record(
                &turn,
                "model_reasoning",
                json!({"callId":format!("frozen-{index}"),"content":reasoning}),
            )?;
        }
        journal.record(&turn,"tool_call",json!({"sequence":0,"tool":"read_public_observation","arguments":{"recorded_action":source["action"]}}))?;
        journal.record(&turn,"tool_result",json!({"sequence":0,"tool":"read_public_observation","success":true,"summary":"Historical observation read; this does not establish recorded command success","details":source["observation"]}))?;
        journal.finish_turn(&turn, "succeeded")?;
    }
    journal.activate()?;
    drop(journal);
    factory.begin_case();
    let runtime = factory.runtime()?;
    factory.phase(&format!("replay/{id}/compact"));
    let start = Instant::now();
    let result =
        ConversationService::new(&runtime, &store, 1000).compact(&conversation, &mut |_| {});
    let seconds = start.elapsed().as_secs_f64();
    let mut row = json!({"case":id,"score":0,"total":questions.len(),"compact_seconds":seconds,"imported_reasoning_events":reasoning_events,"imported_reasoning_bytes":reasoning_bytes,"error":null});
    row["view"] = serde_json::to_value(store.compaction_view(&conversation)?)
        .map_err(|_| "Cannot encode compaction view")?;
    match result {
        Err(error) => row["error"] = json!(error),
        Ok(result) => {
            row["message"] = json!(result.message);
            let journal = store.stage_session(
                &sessions,
                Some(&conversation),
                None,
                chrono::Utc::now().fixed_offset(),
            )?;
            let history = journal.model_history(None)?;
            let text = format!(
                "<PROBLEM_STATEMENT>\n{}\n</PROBLEM_STATEMENT>\n{}",
                case["problem"].as_str().unwrap(),
                history
                    .iter()
                    .map(|m| format!("{:?}: {}", m.role, m.content))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            row["context_bytes"] = json!(text.len());
            factory.phase(&format!("replay/{id}/probe"));
            let content=json!({"context":text,"questions":questions.iter().map(|(id,q)|(id.clone(),q["question"].clone())).collect::<serde_json::Map<_,_>>()}).to_string();
            let probe_start = Instant::now();
            let response = factory.provider().summarize(&SummaryRequest {
                system_prompt: include_str!("probe-prompt.txt"),
                content: &content,
                max_output_tokens: factory.config.probe_output_tokens,
            });
            match response {
                Err(error) => row["error"] = json!(error),
                Ok(reply) if reply.finish_reason != "stop" => {
                    row["error"] = json!("Probe did not finish")
                }
                Ok(reply) => {
                    let text = reply
                        .content
                        .trim()
                        .trim_start_matches("```json")
                        .trim_start_matches("```")
                        .trim_end_matches("```")
                        .trim();
                    match serde_json::from_str::<Value>(text) {
                        Ok(answers) if answers.is_object() => {
                            row["probe"] = score(case, &answers);
                            row["score"] = row["probe"]["score"].clone();
                            row["probe_usage"] = json!(reply.usage);
                        }
                        _ => row["error"] = json!("Invalid probe JSON"),
                    }
                }
            }
            row["probe_seconds"] = json!(probe_start.elapsed().as_secs_f64());
        }
    }
    save(&dir.join("result.json"), &row)?;
    Ok(row)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_or_wrong_answers_stay_in_the_denominator() {
        let case = json!({"questions":{"file":{"question":"file","expected":"solution.py","match":"exact"},"error":{"question":"error","expected":"ValueError","match":"contains"}}});
        let result = score(
            &case,
            &json!({"file":"/testbed/solution.py","error":"unknown"}),
        );
        assert_eq!(result["score"], 1);
        assert_eq!(result["total"], 2);
        let missing = score(&case, &json!({}));
        assert_eq!(missing["score"], 0);
        assert_eq!(missing["total"], 2);
    }
    #[test]
    fn case_ids_cannot_escape_output_directory() {
        for id in ["../other", "/tmp/other", "a/b", ""] {
            assert!(identifier(&json!({"id":id})).is_err());
        }
    }
}
