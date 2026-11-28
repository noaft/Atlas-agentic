use atlas_agentic::conversations::*;
fn checkpoint(id: &ConversationId, messages: &[ConversationMessage]) -> MemoryCheckpoint {
    MemoryCheckpoint {
        version: 1,
        policy_version: 1,
        conversation_id: id.clone(),
        checkpoint_id: "one".into(),
        created_at: chrono::Utc::now(),
        model: "fake".into(),
        trigger: CompactionTrigger::Manual,
        occupancy_percent: 20.0,
        estimated: true,
        requested_blocks: 1,
        compacted_message_count: 2,
        prefix_fingerprint: memory_fingerprint(&messages[..2]).unwrap(),
        blocks: vec![MemoryBlock {
            start_index: 0,
            end_index_exclusive: 2,
            content: "remember".into(),
        }],
        summary_usage: vec![],
    }
}
#[test]
fn disabled_compaction_creates_no_memory_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let meta = store.create_turn("first", "answer").unwrap();
    let before = store.load(&meta.id).unwrap();
    let cp = checkpoint(&meta.id, &before.messages);
    let error = store.replace_memory(&meta.id, None, &cp).unwrap_err();
    assert!(error.contains("disabled"));
    assert!(store.load_memory(&meta.id).unwrap().is_none());
    assert!(!dir.path().join("memory").exists());
    assert_eq!(store.load(&meta.id).unwrap(), before);
}
#[test]
fn execution_leases_are_per_conversation_and_release_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let a = ConversationId::new();
    let b = ConversationId::new();
    let guard = store.acquire_execution(&a).unwrap();
    assert!(store.acquire_execution(&a).is_err());
    assert!(store.acquire_execution(&b).is_ok());
    drop(guard);
    assert!(store.acquire_execution(&a).is_ok());
}

#[test]
fn existing_memory_checkpoint_cannot_override_session_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(dir.path().into());
    let meta = store.create_turn("first", "answer").unwrap();
    let cp = checkpoint(&meta.id, &store.load(&meta.id).unwrap().messages);
    std::fs::create_dir(dir.path().join("memory")).unwrap();
    let path = dir.path().join("memory").join(format!("{}.json", meta.id));
    let original = serde_json::to_vec(&cp).unwrap();
    std::fs::write(&path, &original).unwrap();
    assert!(store.load_memory(&meta.id).unwrap().is_none());
    assert_eq!(store.load(&meta.id).unwrap().messages[0].content, "first");
    assert_eq!(std::fs::read(path).unwrap(), original);
}
