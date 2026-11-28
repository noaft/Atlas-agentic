//! Compaction is intentionally unavailable while session context is authoritative.
use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    conversations::{ConversationService, ConversationStore},
    models::{ModelProvider, ModelRequest, SummaryRequest, SummaryResponse},
    Runtime,
};
struct NoInference;
impl ModelProvider for NoInference {
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        panic!("disabled compaction must not invoke a model")
    }
    fn summarize(&self, _: &SummaryRequest) -> Result<SummaryResponse, String> {
        panic!("disabled compaction must not summarize")
    }
}
#[test]
fn manual_compaction_is_disabled_without_inference_or_mutating_history() {
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let saved = store
        .create_turn("keep original input", "keep original answer")
        .unwrap();
    let before = store.load(&saved.id).unwrap();
    let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'\nconversation_summary_prompt='summary'\n[memory]\nenabled=true").unwrap();
    let runtime = Runtime::new(AgentRegistry::new(vec![Box::new(LocalAgent::new(
        def,
        Box::new(NoInference),
    ))]));
    let error = ConversationService::new(&runtime, &store, 1)
        .compact(&saved.id, &mut |_| panic!("no compact progress"))
        .unwrap_err();
    assert!(error.contains("disabled"));
    assert_eq!(store.load(&saved.id).unwrap(), before);
    assert!(!data.path().join("memory").exists());
}
