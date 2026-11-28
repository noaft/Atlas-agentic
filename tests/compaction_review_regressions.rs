use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{ModelLimits, ModelProvider, ModelRequest, TokenEstimate},
    Runtime,
};
struct Budget;
impl ModelProvider for Budget {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        panic!("overflow must be rejected before inference")
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        Ok(Some(ModelLimits {
            context_window: 10000,
            max_output_tokens: 1000,
        }))
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        assert!(r.history.iter().any(|m| m.content == "protected original"));
        Ok(Some(TokenEstimate {
            tokens: 10001,
            estimated: true,
        }))
    }
}
#[test]
fn oversized_session_fails_explicitly_without_compacting_or_truncating_history() {
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let meta = store.create_turn("protected original", "answer").unwrap();
    let before = store.load(&meta.id).unwrap();
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(Budget),
    ))]));
    let error = ConversationService::new(&runtime, &store, 1)
        .ask("new", Some(&meta.id), &mut |_| {})
        .unwrap_err();
    assert!(error.contains("exceeds model context"));
    assert_eq!(store.load(&meta.id).unwrap(), before);
}
