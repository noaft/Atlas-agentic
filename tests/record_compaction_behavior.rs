use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{
        ModelLimits, ModelProvider, ModelRequest, SummaryRequest, SummaryResponse, TokenEstimate,
    },
    Runtime,
};
use serde_json::{json, Value};
use std::{cell::RefCell, rc::Rc};
struct Records {
    calls: Rc<RefCell<Vec<Value>>>,
    broken: bool,
}
impl ModelProvider for Records {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        Ok(r#"{"type":"final","content":"done"}"#.into())
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 16000,
            max_output_tokens: 2000,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        Ok(Some(TokenEstimate {
            tokens: (r.system_prompt.len()
                + r.user_prompt.len()
                + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                as u64,
            estimated: true,
        }))
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        let p: Value = serde_json::from_str(r.content).unwrap();
        self.calls.borrow_mut().push(p.clone());
        let sources = p["sources"].as_array().unwrap();
        let id = sources[0]["itemId"]
            .as_str()
            .or_else(|| sources[0]["childId"].as_str())
            .unwrap();
        Ok(SummaryResponse {
            content: if self.broken {
                "{\"records\":[".into()
            } else {
                json!({"target":"Fix authentication","records":[{"action":"Limit retries","change":"Changed src/auth.rs; desktop remains unchecked"}],"processedThrough":id,"done":sources.len()==1}).to_string()
            },
            finish_reason: "stop".into(),
            usage: None,
        })
    }
}
fn fixture(
    broken: bool,
) -> (
    tempfile::TempDir,
    ConversationStore,
    Runtime,
    Rc<RefCell<Vec<Value>>>,
    atlas_agentic::conversations::ConversationId,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let saved = store
        .create_turn(&"earlier input ".repeat(450), &"earlier answer ".repeat(40))
        .unwrap();
    store.append_turn(&saved.id, "recent1", "answer1").unwrap();
    store.append_turn(&saved.id, "recent2", "answer2").unwrap();
    let calls = Rc::new(RefCell::new(vec![]));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nchunk_budget_percent=100").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Records {
            calls: calls.clone(),
            broken,
        }),
    ))]));
    (dir, store, runtime, calls, saved.id)
}
#[test]
fn record_batches_continue_without_repeating_consumed_input_and_survive_restart() {
    let (_dir, store, runtime, calls, id) = fixture(false);
    ConversationService::new(&runtime, &store, 40)
        .compact(&id, &mut |_| {})
        .unwrap();
    let calls = calls.borrow();
    assert!(
        calls.len() >= 2,
        "source batches: {:?}",
        calls
            .iter()
            .map(|p| p["sources"].as_array().map(|s| s
                .iter()
                .map(|v| (
                    v["itemId"].clone(),
                    v["message"]["content"].as_str().map(str::len)
                ))
                .collect::<Vec<_>>()))
            .collect::<Vec<_>>()
    );
    assert_ne!(
        calls[0]["sources"][0]["itemId"],
        calls[1]["sources"][0]["itemId"]
    );
    let view = store.compaction_view(&id).unwrap();
    let encoded = serde_json::to_value(view).unwrap();
    let context = &encoded["roots"][0]["summary"]["recordContext"];
    assert_eq!(context["target"], "Fix authentication");
    assert!(!context["records"][0]["id"].as_str().unwrap().is_empty());
    assert!(context["records"][0].get("sources").is_none());
    assert_eq!(store.load(&id).unwrap().messages.len(), 6);
}
#[test]
fn incomplete_json_does_not_replace_checkpoint_or_raw_history() {
    let (_dir, store, runtime, calls, id) = fixture(true);
    let before = store.load(&id).unwrap().messages;
    assert!(ConversationService::new(&runtime, &store, 40)
        .compact(&id, &mut |_| {})
        .is_err());
    assert_eq!(store.load(&id).unwrap().messages, before);
    assert!(store.compaction_view(&id).unwrap().checkpoint_id.is_none());
    assert_eq!(calls.borrow().len(), 1);
}

struct Cleanup {
    calls: Rc<RefCell<Vec<String>>>,
    ranking: bool,
}
impl ModelProvider for Cleanup {
    fn complete(&self, r: &ModelRequest) -> Result<String, String> {
        self.calls
            .borrow_mut()
            .push(format!("chat:{:?}", r.history));
        Ok(r#"{"type":"final","content":"done"}"#.into())
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 16000,
            max_output_tokens: 2000,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        Ok(Some(TokenEstimate {
            tokens: (r.system_prompt.len()
                + r.user_prompt.len()
                + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                as u64,
            estimated: true,
        }))
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        let p: Value = serde_json::from_str(r.content).unwrap();
        let op = p["operation"].as_str().unwrap();
        self.calls.borrow_mut().push(op.into());
        let content = if op == "select_records" {
            let records = p["records"].as_array().unwrap();
            let ids: Vec<_> = records.iter().map(|r| r["id"].clone()).collect();
            let keep_only = self.ranking && p["rankingRound"] != true;
            let mut selection = if keep_only {
                json!({"keep":ids,"drop":[],"join":[]})
            } else {
                json!({"keep":[],"drop":ids,"join":[]})
            };
            if p["rankingRound"] == true {
                selection["scores"] = Value::Object(
                    records
                        .iter()
                        .map(|r| (r["id"].as_str().unwrap().to_owned(), json!(0)))
                        .collect(),
                );
            }
            self.calls
                .borrow_mut()
                .push(format!("selector-context:{}", p["latestConversation"]));
            selection
        } else {
            let sources = p["sources"].as_array().unwrap();
            let last = sources.last().unwrap()["itemId"].clone();
            json!({"target":"Keep authentication correct","records":[{"action":"obsolete inspection","change":"obsolete-marker ".repeat(45)}],"processedThrough":last,"done":true})
        };
        Ok(SummaryResponse {
            content: content.to_string(),
            finish_reason: "stop".into(),
            usage: None,
        })
    }
}
#[test]
fn cleanup_runs_only_when_full_and_drop_never_resurrects_raw_context() {
    for (budget, expected_select) in [(20, false), (1, true)] {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::at(dir.path().into());
        let saved = store
            .create_turn(&"raw-should-stay-covered ".repeat(350), "answer")
            .unwrap();
        store.append_turn(&saved.id, "recent1", "a").unwrap();
        store.append_turn(&saved.id, "recent2", "a").unwrap();
        let calls = Rc::new(RefCell::new(vec![]));
        let def=LocalAgentDefinition::from_toml(&format!("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\ncompact_budget_percent={budget}\nchunk_budget_percent=100")).unwrap();
        let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
            def,
            Box::new(Cleanup {
                calls: calls.clone(),
                ranking: false,
            }),
        ))]));
        let service = ConversationService::new(&runtime, &store, 40);
        service.compact(&saved.id, &mut |_| {}).unwrap();
        assert_eq!(
            calls.borrow().iter().any(|s| s == "select_records"),
            expected_select
        );
        let view = store.compaction_view(&saved.id).unwrap();
        assert!(view.warnings.is_empty(), "{:?}", view.warnings);
        service
            .ask("continue", Some(&saved.id), &mut |_| {})
            .unwrap();
        let calls = calls.borrow();
        let chat = calls.iter().find(|s| s.starts_with("chat:")).unwrap();
        assert!(!chat.contains("raw-should-stay-covered"));
        assert_eq!(chat.contains("obsolete-marker"), !expected_select);
    }
}

#[test]
fn oversized_single_event_is_fragmented_without_truncating_the_source() {
    let (_dir, store, runtime, calls, id) = fixture(false);
    store
        .append_turn(&id, &"🦀 source ".repeat(2400), "answer")
        .unwrap();
    store.append_turn(&id, "tail3", "answer").unwrap();
    store.append_turn(&id, "tail4", "answer").unwrap();
    let raw = store.load(&id).unwrap().messages;
    ConversationService::new(&runtime, &store, 40)
        .compact(&id, &mut |_| {})
        .unwrap();
    let calls = calls.borrow();
    assert!(calls
        .iter()
        .flat_map(|p| p["sources"].as_array().unwrap())
        .any(|s| s["itemId"]
            .as_str()
            .is_some_and(|id| id.contains("/a") || id.contains("/b"))));
    assert_eq!(store.load(&id).unwrap().messages, raw);
    assert!(store.compaction_view(&id).unwrap().warnings.is_empty());
}

struct TruncatedOnce {
    calls: Rc<RefCell<Vec<Value>>>,
}
impl ModelProvider for TruncatedOnce {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        panic!("manual compact cannot chat")
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 16000,
            max_output_tokens: 2000,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        Ok(Some(TokenEstimate {
            tokens: (r.system_prompt.len()
                + r.user_prompt.len()
                + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                as u64,
            estimated: true,
        }))
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        let p: Value = serde_json::from_str(r.content).unwrap();
        let mut calls = self.calls.borrow_mut();
        calls.push(p.clone());
        if calls.len() == 1 {
            return Ok(SummaryResponse {
                content: "{\"records\":[".into(),
                finish_reason: "length".into(),
                usage: None,
            });
        }
        let sources = p["sources"].as_array().unwrap();
        Ok(SummaryResponse{content:json!({"target":"Continue safely","records":[{"action":"Inspect","change":"Read src/auth.rs; no edits"}],"processedThrough":sources.last().unwrap()["itemId"],"done":true}).to_string(),finish_reason:"stop".into(),usage:None})
    }
}
#[test]
fn truncated_output_retries_smaller_sources_without_applying_partial_json() {
    let (_dir, store, _, _, id) = fixture(false);
    let calls = Rc::new(RefCell::new(vec![]));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nchunk_budget_percent=100").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(TruncatedOnce {
            calls: calls.clone(),
        }),
    ))]));
    ConversationService::new(&runtime, &store, 40)
        .compact(&id, &mut |_| {})
        .unwrap();
    let calls = calls.borrow();
    assert!(calls.len() >= 2);
    assert!(
        calls[1]["sources"].as_array().unwrap().len()
            < calls[0]["sources"].as_array().unwrap().len()
    );
    assert!(store.compaction_view(&id).unwrap().warnings.is_empty());
}

#[test]
fn job_limit_publishes_complete_prefix_and_leaves_the_tail_raw() {
    let (_dir, store, _, _, id) = fixture(false);
    let calls = Rc::new(RefCell::new(vec![]));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\nchunk_budget_percent=100\nmax_summary_jobs=1").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Records {
            calls: calls.clone(),
            broken: false,
        }),
    ))]));
    ConversationService::new(&runtime, &store, 40)
        .compact(&id, &mut |_| {})
        .unwrap();
    assert_eq!(calls.borrow().len(), 1);
    let view = store.compaction_view(&id).unwrap();
    assert!(view.warnings.is_empty());
    assert_eq!(view.roots[0].source_item_ids.len(), 1);
    assert_eq!(store.load(&id).unwrap().messages.len(), 6);
}

#[test]
fn ranking_round_can_revisit_kept_records_and_receives_manual_conversation() {
    let (_dir, store, _, _, id) = fixture(false);
    let calls = Rc::new(RefCell::new(vec![]));
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'\n[event_compaction]\ncompact_budget_percent=1\nchunk_budget_percent=100").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Cleanup {
            calls: calls.clone(),
            ranking: true,
        }),
    ))]));
    ConversationService::new(&runtime, &store, 40)
        .compact(&id, &mut |_| {})
        .unwrap();
    let calls = calls.borrow();
    assert_eq!(
        calls
            .iter()
            .filter(|s| s.as_str() == "select_records")
            .count(),
        2
    );
    assert!(calls
        .iter()
        .any(|s| s.starts_with("selector-context:") && s.contains("recent2")));
    let view = store.compaction_view(&id).unwrap();
    assert!(view.roots.iter().all(|n| n
        .summary
        .record_context
        .as_ref()
        .unwrap()
        .records
        .is_empty()));
    assert_eq!(view.compact_budget_reached, Some(true));
}
