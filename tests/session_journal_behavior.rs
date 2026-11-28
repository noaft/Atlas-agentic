use atlas_agentic::{
    conversations::ConversationId,
    observability::ObservabilityConfig,
    sessions::{ContextCursor, SessionStore},
};
use chrono::DateTime;
use serde_json::json;
use std::fs;
fn at(value: &str) -> chrono::DateTime<chrono::FixedOffset> {
    DateTime::parse_from_rfc3339(value).unwrap()
}
#[test]
fn session_is_created_on_first_send_and_resumes_its_original_dated_file() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store
        .open(
            None,
            Some("native-draft"),
            at("2026-11-23T08:09:10.123456+07:00"),
        )
        .unwrap();
    let id = journal.id();
    let directory = journal.path().to_owned();
    assert!(directory.ends_with(format!("2026/11/23/080910123456_{id}.json")));
    assert!(directory.is_file());
    assert_eq!(
        fs::read_dir(directory.parent().unwrap()).unwrap().count(),
        1
    );
    let turn = journal.start_turn("hello").unwrap();
    journal
        .record(
            &turn,
            "tool_call",
            json!({"tool":"read_file","arguments":{"path":"README.md"}}),
        )
        .unwrap();
    let cursor = ContextCursor {
        history_message_start: 4,
        checkpoint_id: Some("checkpoint".into()),
        prepared_event: None,
    };
    journal
        .prepare_context(&turn, cursor, json!({"input":"next"}))
        .unwrap();
    journal.finish_turn(&turn, "failed").unwrap();
    let before = journal.events().unwrap();
    assert_eq!(before.len(), 4);
    assert!(before
        .windows(2)
        .all(|w| w[0].sequence + 1 == w[1].sequence));
    assert!(before.iter().all(|e| e.session_id == id));
    drop(journal);
    let journal = store
        .open(None, Some("native-draft"), at("2027-01-01T00:00:00+07:00"))
        .unwrap();
    assert_eq!(journal.id(), id);
    assert_eq!(journal.path(), directory);
    assert_eq!(
        journal
            .metadata()
            .unwrap()
            .context_cursor
            .history_message_start,
        4
    );
    assert_eq!(
        journal.metadata().unwrap().context_cursor.prepared_event,
        Some(3)
    );
    let turn = journal.start_turn("retry").unwrap();
    journal.finish_turn(&turn, "succeeded").unwrap();
    assert_eq!(journal.events().unwrap().len(), 6);
    let other = store.open(Some(&id), None, at("2026-11-23T00:00:00Z"));
    assert!(
        other.is_err(),
        "session lease must reject concurrent writers"
    );
}
#[test]
fn session_json_is_updated_live_and_recovers_an_unfinished_turn() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store.open(None, None, at("2026-11-23T23:59:59Z")).unwrap();
    let id = journal.id();
    let dir = journal.path().to_owned();
    let turn = journal.start_turn("task").unwrap();
    journal
        .record(
            &turn,
            "wakeup",
            json!({"executionId":"example","status":"running"}),
        )
        .unwrap();
    let event = dir.clone();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(event).unwrap()).unwrap()["events"]
            [1]["kind"],
        "wakeup"
    );
    drop(journal);
    fs::write(dir.with_extension("incomplete.tmp"), "partial").unwrap();
    let journal = store
        .open(Some(&id), None, at("2026-11-24T00:00:01Z"))
        .unwrap();
    assert_eq!(
        journal.events().unwrap().last().unwrap().kind,
        "turn_recovered"
    );
    assert!(journal.metadata().unwrap().active_turn.is_none());
    assert_eq!(journal.path(), dir);
}
#[test]
fn session_limits_and_paths_are_validated_and_corruption_is_not_silently_replaced() {
    let data = tempfile::tempdir().unwrap();
    let mut config = ObservabilityConfig::default().session;
    config.directory = "../outside".into();
    assert!(SessionStore::new(data.path(), config).is_err());
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store.open(None, None, at("2026-11-23T00:00:00Z")).unwrap();
    let id = journal.id();
    let dir = journal.path().to_owned();
    drop(journal);
    fs::write(&dir, r#"{"version":999}"#).unwrap();
    assert!(store
        .open(Some(&id), None, at("2026-11-23T00:00:00Z"))
        .is_err());
}
#[test]
fn journal_redacts_credentials_and_explicitly_marks_bounded_text() {
    let data = tempfile::tempdir().unwrap();
    let mut config = ObservabilityConfig::default().session;
    config.max_text_chars = 32;
    let store = SessionStore::new(data.path(), config).unwrap();
    let journal = store.open(None, None, at("2026-11-23T00:00:00Z")).unwrap();
    let turn = journal.start_turn("hello").unwrap();
    atlas_agentic::diagnostics::protect_secret("journal-test-credential");
    journal.record(&turn,"tool_result",json!({"output":"journal-test-credential","detail":"x".repeat(100),"apiKey":"do-not-store"})).unwrap();
    let events = journal.events().unwrap();
    let event = events.last().unwrap();
    let text = serde_json::to_string(event).unwrap();
    assert!(!text.contains("journal-test-credential"));
    assert!(!text.contains("do-not-store"));
    assert!(event.truncated);
}
#[cfg(unix)]
#[test]
fn session_files_are_private_and_symlinked_session_files_are_rejected() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store
        .open(
            Some(&ConversationId::new()),
            None,
            at("2026-11-23T00:00:00Z"),
        )
        .unwrap();
    let turn = journal.start_turn("hello").unwrap();
    let dir = journal.path().to_owned();
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(dir.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let outside = tempfile::tempdir().unwrap();
    fs::rename(&dir, dir.with_extension("old")).unwrap();
    symlink(outside.path().join("victim.json"), &dir).unwrap();
    assert!(journal.record(&turn, "tool_call", json!({})).is_err());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn session_archive_moves_trace_and_can_restore_it_for_a_failed_conversation_delete() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store
        .open(None, Some("draft"), at("2026-11-23T00:00:00Z"))
        .unwrap();
    let id = journal.id();
    let original = journal.path().to_owned();
    let turn = journal.start_turn("task").unwrap();
    journal.finish_turn(&turn, "succeeded").unwrap();
    assert!(
        store.archive(&id).is_err(),
        "active session lease must protect its files"
    );
    drop(journal);
    let archive = store.archive(&id).unwrap().unwrap();
    assert!(!original.exists());
    assert!(store.find(&id).unwrap().is_none());
    archive.restore().unwrap();
    assert_eq!(store.find(&id).unwrap().unwrap(), original);
    let journal = store
        .open(None, Some("draft"), at("2027-01-01T00:00:00Z"))
        .unwrap();
    assert_eq!(journal.id(), id);
}

#[test]
fn embedded_json_credentials_are_redacted_in_context_continuations() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store.open(None, None, at("2026-11-23T00:00:00Z")).unwrap();
    let turn = journal.start_turn("task").unwrap();
    journal.record(&turn,"context_prepared",json!({"cursor":ContextCursor::default(),"selection":{"input":r#"{"tool_results":[{"args":{"password":"embedded-secret"}}]}"#}})).unwrap();
    let events = serde_json::to_string(&journal.events().unwrap()).unwrap();
    assert!(!events.contains("embedded-secret"));
}

#[test]
fn session_discovery_remains_independent_of_the_legacy_index_limit() {
    let data = tempfile::tempdir().unwrap();
    let mut config = ObservabilityConfig::default().session;
    config.max_index_bytes = 1024;
    let store = SessionStore::new(data.path(), config).unwrap();
    let mut first = None;
    let mut rejected = false;
    for n in 0..30 {
        match store.open(
            None,
            Some(&format!("draft-{n}")),
            at("2026-11-23T00:00:00Z"),
        ) {
            Ok(journal) => {
                first.get_or_insert(journal.id());
            }
            Err(_) => {
                rejected = true;
                break;
            }
        }
    }
    assert!(!rejected);
    assert!(!data.path().join("sessions/index.json").exists());
    let id = first.unwrap();
    assert!(store.find(&id).unwrap().is_some());
    assert!(store
        .open(Some(&id), None, at("2026-11-23T00:00:00Z"))
        .is_ok());
}

#[test]
fn simultaneous_sessions_have_distinct_json_files_in_the_same_day() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let first = store.open(None, None, at("2026-11-24T08:00:00Z")).unwrap();
    let second = store.open(None, None, at("2026-11-24T08:00:00Z")).unwrap();
    assert_ne!(first.path(), second.path());
    let day = data.path().join("sessions/2026/11/24");
    let files: Vec<_> = fs::read_dir(day)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 2);
    assert!(files
        .iter()
        .all(|p| p.is_file() && p.extension().unwrap() == "json"));
}

#[test]
fn aggregate_limit_preserves_last_complete_session_and_blocks_further_writes() {
    let data = tempfile::tempdir().unwrap();
    let mut config = ObservabilityConfig::default().session;
    config.max_event_bytes = 1024;
    config.max_text_chars = 128;
    config.max_session_bytes = 2048;
    let store = SessionStore::new(data.path(), config).unwrap();
    let journal = store.open(None, None, at("2026-11-24T08:00:00Z")).unwrap();
    let turn = journal.start_turn("hello").unwrap();
    let mut last_good = fs::read(journal.path()).unwrap();
    let mut failed = false;
    for _ in 0..20 {
        if journal
            .record(&turn, "progress", json!({"text":"x".repeat(100)}))
            .is_err()
        {
            failed = true;
            break;
        }
        last_good = fs::read(journal.path()).unwrap();
    }
    assert!(failed);
    assert_eq!(fs::read(journal.path()).unwrap(), last_good);
    assert!(journal.check().is_err());
    assert!(journal.record(&turn, "progress", json!({})).is_err());
}

fn legacy_session(
    data: &std::path::Path,
    corrupt: bool,
) -> (SessionStore, ConversationId, std::path::PathBuf) {
    let id = ConversationId::new();
    let date = at("2026-11-23T08:09:10.123456+07:00");
    let root = data.join("sessions");
    let dir = root.join(format!("2026/11/23/080910123456_{id}"));
    fs::create_dir_all(dir.join("events")).unwrap();
    fs::write(dir.join("session.lock"), "").unwrap();
    fs::write(
        root.join("index.json"),
        serde_json::to_vec(&json!({
            "version":1,"sessions":{id.to_string():date},"drafts":{}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("session.json"),
        serde_json::to_vec(&json!({
            "version":1,"id":id,"firstSentAt":date,"lastSequence":0,
            "activeTurn":null,"lastFinishedTurn":null,
            "contextCursor":{"historyMessageStart":0,"checkpointId":null,"preparedEvent":null}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("events/00000000000000000001.json"),
        if corrupt {
            b"invalid".to_vec()
        } else {
            serde_json::to_vec(&json!({"version":1,"sessionId":id,"turnId":"old-turn",
            "sequence":1,"timestamp":"2026-11-23T01:09:10Z","kind":"turn_started",
            "data":{"input":"original request"},"truncated":false}))
            .unwrap()
        },
    )
    .unwrap();
    let store = SessionStore::new(data, ObservabilityConfig::default().session).unwrap();
    (store, id, dir)
}

#[test]
fn legacy_journal_converts_on_open_without_losing_events_and_recovers_interruption() {
    let data = tempfile::tempdir().unwrap();
    let (store, id, old) = legacy_session(data.path(), false);
    // An older Atlas writer must also prevent conversion.
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(old.join("session.lock"))
        .unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    assert!(store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .is_err());
    drop(lock);
    let journal = store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .unwrap();
    assert!(journal
        .path()
        .ends_with(format!("2026/11/23/080910123456_{id}.json")));
    assert!(old.is_dir());
    assert_eq!(store.find(&id).unwrap().unwrap(), journal.path());
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(journal.path()).unwrap()).unwrap();
    assert_eq!(value["events"][0]["data"]["input"], "original request");
    assert_eq!(value["events"][1]["kind"], "turn_recovered");
    drop(journal);
    assert_eq!(
        store
            .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
            .unwrap()
            .events()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn corrupt_legacy_journal_is_retained_without_publishing_a_replacement() {
    let data = tempfile::tempdir().unwrap();
    let (store, id, old) = legacy_session(data.path(), true);
    assert!(store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .is_err());
    assert!(old.join("events/00000000000000000001.json").exists());
    assert!(!old.with_extension("json").exists());
}

#[test]
fn unopened_legacy_journal_can_be_archived_and_restored() {
    let data = tempfile::tempdir().unwrap();
    let (store, id, old) = legacy_session(data.path(), false);
    let archive = store.archive(&id).unwrap().unwrap();
    assert!(!old.exists());
    archive.restore().unwrap();
    assert!(old.join("session.json").is_file());
    assert!(store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .is_ok());
}

#[test]
fn dated_directory_contains_complete_session_json_without_subdirectories() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store.open(None, None, at("2026-11-24T08:00:00Z")).unwrap();
    journal.start_turn("hello").unwrap();
    let files: Vec<_> = fs::read_dir(data.path().join("sessions/2026/11/24"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1);
    assert!(
        files[0].is_file(),
        "each session must be one file directly in the date directory"
    );
    let doc: serde_json::Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
    assert_eq!(doc["events"][0]["data"]["input"], "hello");
}

#[test]
fn interrupted_conversion_reopens_published_file_and_retains_legacy_copy() {
    let data = tempfile::tempdir().unwrap();
    let (store, id, old) = legacy_session(data.path(), false);
    let metadata: serde_json::Value =
        serde_json::from_slice(&fs::read(old.join("session.json")).unwrap()).unwrap();
    let event: serde_json::Value =
        serde_json::from_slice(&fs::read(old.join("events/00000000000000000001.json")).unwrap())
            .unwrap();
    fs::write(
        old.with_extension("json"),
        serde_json::to_vec(&json!({"version":2,"metadata":metadata,"events":[event]})).unwrap(),
    )
    .unwrap();
    let journal = store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .unwrap();
    assert!(old.is_dir());
    assert_eq!(journal.events().unwrap().len(), 2);
}

#[test]
fn failed_conversion_preserves_legacy_source_and_does_not_publish_oversized_json() {
    let data = tempfile::tempdir().unwrap();
    let (_, id, old) = legacy_session(data.path(), false);
    let path = old.join("events/00000000000000000001.json");
    let mut event: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    event["data"]["input"] = json!("x".repeat(400));
    fs::write(&path, serde_json::to_vec(&event).unwrap()).unwrap();
    let mut config = ObservabilityConfig::default().session;
    config.max_event_bytes = 1024;
    config.max_session_bytes = 1024;
    config.max_text_chars = 128;
    let store = SessionStore::new(data.path(), config).unwrap();
    assert!(store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .is_err());
    assert!(path.is_file());
    assert!(!old.with_extension("json").exists());
}

#[test]
fn divergent_legacy_copy_is_not_deleted_after_interrupted_conversion() {
    let data = tempfile::tempdir().unwrap();
    let (store, id, old) = legacy_session(data.path(), false);
    let metadata: serde_json::Value =
        serde_json::from_slice(&fs::read(old.join("session.json")).unwrap()).unwrap();
    let mut event: serde_json::Value =
        serde_json::from_slice(&fs::read(old.join("events/00000000000000000001.json")).unwrap())
            .unwrap();
    event["data"]["input"] = json!("different request");
    fs::write(
        old.with_extension("json"),
        serde_json::to_vec(&json!({"version":2,"metadata":metadata,"events":[event]})).unwrap(),
    )
    .unwrap();
    let before = fs::read(old.with_extension("json")).unwrap();
    assert!(store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .is_err());
    assert!(old.is_dir());
    assert_eq!(fs::read(old.with_extension("json")).unwrap(), before);
}

#[test]
fn archive_and_restore_move_both_original_and_imported_formats() {
    let data = tempfile::tempdir().unwrap();
    let (store, id, old) = legacy_session(data.path(), false);
    let metadata: serde_json::Value =
        serde_json::from_slice(&fs::read(old.join("session.json")).unwrap()).unwrap();
    let event: serde_json::Value =
        serde_json::from_slice(&fs::read(old.join("events/00000000000000000001.json")).unwrap())
            .unwrap();
    let file = old.with_extension("json");
    fs::write(
        &file,
        serde_json::to_vec(&json!({"version":2,"metadata":metadata,"events":[event]})).unwrap(),
    )
    .unwrap();
    drop(
        store
            .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
            .unwrap(),
    );
    let archive = store.archive(&id).unwrap().unwrap();
    assert!(!file.exists());
    assert!(!old.exists());
    assert!(store.find(&id).unwrap().is_none());
    assert!(store
        .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
        .is_err());
    archive.restore().unwrap();
    assert!(file.is_file());
    assert!(old.is_dir());
    assert_eq!(
        store
            .open(Some(&id), None, at("2026-11-24T00:00:00Z"))
            .unwrap()
            .events()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn staged_continuation_does_not_change_saved_data_until_acceptance() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let first = at("2026-11-24T08:00:00Z");
    let journal = store.stage(None, Some("owner"), first).unwrap();
    let id = journal.id();
    let path = journal.path().to_owned();
    let turn = journal.start_turn("hello").unwrap();
    assert!(!path.exists());
    assert!(store.find(&id).unwrap().is_none());
    journal
        .record(&turn, "response_accepted", json!({}))
        .unwrap();
    journal.finish_turn(&turn, "succeeded").unwrap();
    let bytes = fs::read(&path).unwrap();
    drop(journal);
    let staged = store.stage(None, Some("owner"), first).unwrap();
    assert_eq!(staged.id(), id);
    let turn = staged.start_turn("unaccepted").unwrap();
    staged.finish_turn(&turn, "failed").unwrap();
    drop(staged);
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn model_projection_preserves_exact_text_and_unconfirmed_effects() {
    let data = tempfile::tempdir().unwrap();
    let mut config = ObservabilityConfig::default().session;
    config.max_text_chars = 32;
    let store = SessionStore::new(data.path(), config).unwrap();
    let journal = store.open(None, None, at("2026-11-24T08:00:00Z")).unwrap();
    let input = "full text  ".repeat(200);
    let turn = journal.start_turn(&input).unwrap();
    journal
        .record(
            &turn,
            "tool_call",
            json!({"tool":"write","arguments":"{}","sequence":0}),
        )
        .unwrap();
    journal
        .record(&turn, "tool_started", json!({"tool":"write","sequence":0}))
        .unwrap();
    journal
        .record(
            &turn,
            "assistant",
            json!({"content":"discard this","status":"superseded"}),
        )
        .unwrap();
    journal.finish_turn(&turn, "failed").unwrap();
    let current = journal.start_turn("current").unwrap();
    let history = journal.model_history(Some(&current)).unwrap();
    assert_eq!(history[0].content, input);
    let context = history
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(context.contains("unknown"), "{context}");
    assert!(!context.contains("discard this"));
    assert!(!context.contains("current"));
}

#[test]
fn incomplete_turn_is_readable_during_lease_and_activity_timestamps_stay_stable() {
    use atlas_agentic::conversations::ConversationStore;
    let data = tempfile::tempdir().unwrap();
    let sessions = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let chats = ConversationStore::at(data.path().into());
    let journal = chats
        .stage_session(&sessions, None, None, at("2026-11-24T08:00:00Z"))
        .unwrap();
    let turn = journal.start_turn("Inspect").unwrap();
    journal
        .record(
            &turn,
            "tool_call",
            json!({"sequence":0,"tool":"read_file","arguments":"{}"}),
        )
        .unwrap();
    journal
        .record(&turn, "model_error", json!({"error":"timeout"}))
        .unwrap();
    journal.finish_turn(&turn, "failed").unwrap();
    let first = chats.load(&journal.id()).unwrap();
    assert_eq!(first.messages.len(), 2);
    assert!(first.activities[0].interrupted);
    assert_eq!(chats.list().unwrap(), vec![first.metadata.clone()]);
    assert_eq!(chats.load(&journal.id()).unwrap(), first);
    assert_eq!(
        journal
            .metadata()
            .unwrap()
            .conversation
            .unwrap()
            .message_count,
        2
    );
}

#[test]
fn legacy_history_overlays_truncated_committed_trace_without_duplicating_messages() {
    use atlas_agentic::conversations::{
        ConversationMessage, ConversationMetadata, ConversationStore, MessageRole,
    };
    for with_marker in [true, false] {
        let data = tempfile::tempdir().unwrap();
        let time = at("2026-11-24T08:00:00Z");
        let sessions =
            SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
        let journal = sessions.open(None, None, time).unwrap();
        let id = journal.id();
        let turn = journal
            .start_turn(if with_marker {
                "truncated"
            } else {
                "truncated full question"
            })
            .unwrap();
        journal
            .record(
                &turn,
                "tool_call",
                json!({"tool":"read_file","sequence":0,"arguments":"{}"}),
            )
            .unwrap();
        journal
        .record(
            &turn,
            "tool_result",
            json!({"tool":"read_file","sequence":0,"success":true,"details":"original evidence"}),
        )
        .unwrap();
        journal
        .record(
            &turn,
            "assistant",
            json!({"content":if with_marker {"truncated answer"} else {"truncated answer and more"},"status":"succeeded"}),
        )
        .unwrap();
        if with_marker {
            journal
                .record(&turn, "conversation_committed", json!({"messageCount":2}))
                .unwrap();
            journal.finish_turn(&turn, "succeeded").unwrap();
        }
        let saved_at = chrono::Utc::now();
        let file = journal.path().to_owned();
        let original = fs::read(&file).unwrap();
        drop(journal);
        let meta = ConversationMetadata {
            id: id.clone(),
            title: "Original title".into(),
            title_attempted: true,
            created_at: time.to_utc(),
            updated_at: time.to_utc(),
            message_count: 2,
            workspace_path: None,
            permission_mode: None,
        };
        fs::write(
            data.path().join("conversations.json"),
            serde_json::to_vec(&json!({"version":1,"conversations":[meta]})).unwrap(),
        )
        .unwrap();
        fs::create_dir(data.path().join("conversations")).unwrap();
        let history = data
            .path()
            .join("conversations")
            .join(format!("{id}.jsonl"));
        let rows = [
            (MessageRole::User, "truncated full question"),
            (MessageRole::Assistant, "truncated answer and more"),
        ]
        .into_iter()
        .map(|(role, content)| {
            serde_json::to_string(&ConversationMessage {
                role,
                content: content.into(),
                created_at: saved_at,
            })
            .unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(&history, &rows).unwrap();
        let store = ConversationStore::at(data.path().into());
        let staged = store
            .stage_session(&sessions, Some(&id), None, time)
            .unwrap();
        assert_eq!(staged.conversation().unwrap().messages.len(), 2);
        let model = staged.model_history(None).unwrap();
        assert_eq!(model.len(), if with_marker { 4 } else { 5 });
        assert_eq!(model[0].content, "truncated full question");
        assert!(model[2].content.contains("original evidence"));
        assert_eq!(model[3].content, "truncated answer and more");
        drop(staged);
        assert_eq!(fs::read(&file).unwrap(), original);
        store.rename(&id, "New title").unwrap();
        assert_eq!(fs::read_to_string(&history).unwrap(), rows);
        assert_eq!(store.load(&id).unwrap().messages.len(), 2);
        store.delete(&id).unwrap();
        assert!(store.list().unwrap().is_empty());
        assert!(!history.exists());
        assert_eq!(
            fs::read_to_string(data.path().join("trash").join(format!("{id}.jsonl"))).unwrap(),
            rows
        );
        fs::remove_dir_all(data.path().join("trash")).unwrap();
        assert!(store.list().unwrap().is_empty());
        assert!(store.load(&id).is_err());
    }
}

#[test]
fn saved_id_continuation_preserves_original_draft_binding() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let time = at("2026-11-24T08:00:00Z");
    let journal = store.open(None, Some("draft-owner"), time).unwrap();
    let id = journal.id();
    drop(journal);
    let journal = store.open(Some(&id), Some("saved-owner"), time).unwrap();
    assert_eq!(journal.id(), id);
    drop(journal);
    assert_eq!(
        store.stage(None, Some("draft-owner"), time).unwrap().id(),
        id
    );
}

#[test]
fn child_evidence_retains_run_identity_and_precise_error() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store.open(None, None, at("2026-11-24T08:00:00Z")).unwrap();
    let turn = journal.start_turn("review").unwrap();
    journal.record(&turn,"tool_result",json!({"agentRunId":"child-run-42","tool":"read_file","success":false,"details":"file\nmissing:  exact reason"})).unwrap();
    let history = journal.model_history(None).unwrap();
    assert!(history[1].content.contains("child-run-42"));
    assert!(history[1].content.contains("file\nmissing:  exact reason"));
}

#[test]
fn context_projects_validated_progress_as_intent_and_excludes_stream_previews() {
    let data = tempfile::tempdir().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store.open(None, None, at("2026-11-24T08:00:00Z")).unwrap();
    let turn = journal.start_turn("review").unwrap();
    journal
        .record(
            &turn,
            "progress_preview",
            json!({"message":"unfinished preview"}),
        )
        .unwrap();
    journal
        .record(&turn, "progress", json!({"message":"checking records"}))
        .unwrap();
    let history = journal.model_history(None).unwrap();
    assert_eq!(history.len(), 2);
    assert!(history[1].content.contains("checking records"));
    assert!(history[1].content.contains("not a completed action"));
}

#[test]
fn legacy_draft_recovers_native_authority_from_its_root_turn() {
    use atlas_agentic::{conversations::ConversationStore, permissions::PermissionMode};
    let data = tempfile::tempdir().unwrap();
    let owner = tempfile::tempdir().unwrap();
    let path = owner.path().canonicalize().unwrap();
    let store = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let time = at("2026-11-24T08:00:00Z");
    let original = store.open(None, Some("old-draft"), time).unwrap();
    let turn = original.start_turn("old send").unwrap();
    original
        .record(
            &turn,
            "turn_context",
            json!({"workspacePath":path,"permissionMode":"workspace"}),
        )
        .unwrap();
    original.finish_turn(&turn, "failed").unwrap();
    let later = original.start_turn("restricted send").unwrap();
    original
        .record(
            &later,
            "turn_context",
            json!({"workspacePath":path,"permissionMode":"ask"}),
        )
        .unwrap();
    original.finish_turn(&later, "failed").unwrap();
    let bytes = fs::read(original.path()).unwrap();
    let file = original.path().to_owned();
    drop(original);
    let chats = ConversationStore::at(data.path().into());
    let staged = chats
        .stage_session(&store, None, Some("old-draft"), time)
        .unwrap();
    let metadata = staged.conversation().unwrap().metadata;
    assert_eq!(metadata.workspace_path, Some(path));
    assert_eq!(metadata.permission_mode, Some(PermissionMode::Ask));
    drop(staged);
    assert_eq!(fs::read(file).unwrap(), bytes);
}

#[test]
fn abandoned_tool_turn_shows_activity_without_a_new_send() {
    use atlas_agentic::conversations::ConversationStore;
    let data = tempfile::tempdir().unwrap();
    let chats = ConversationStore::at(data.path().into());
    let sessions = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = chats
        .stage_session(&sessions, None, None, at("2026-11-24T08:00:00Z"))
        .unwrap();
    let id = journal.id();
    let turn = journal.start_turn("act").unwrap();
    journal
        .record(
            &turn,
            "tool_call",
            json!({"tool":"write","arguments":"{}","sequence":0}),
        )
        .unwrap();
    journal
        .record(&turn, "tool_started", json!({"tool":"write","sequence":0}))
        .unwrap();
    let bytes = fs::read(journal.path()).unwrap();
    let file = journal.path().to_owned();
    drop(journal);
    let saved = chats.load(&id).unwrap();
    assert!(saved.activities[0].interrupted);
    assert!(saved.activities[0]
        .records
        .iter()
        .any(|r| r.tool.as_deref() == Some("write")));
    assert_eq!(saved.messages.len(), 2);
    assert_eq!(fs::read(file).unwrap(), bytes);
}

#[test]
fn literal_json_chat_messages_keep_spacing_and_noncredential_fields() {
    let data = tempfile::tempdir().unwrap();
    let sessions = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = sessions
        .open(None, None, at("2026-11-24T08:00:00Z"))
        .unwrap();
    let text = r#" { "token": 12, "name": "hello" } "#;
    let turn = journal.start_turn(text).unwrap();
    journal
        .record(
            &turn,
            "assistant",
            json!({"content":text,"status":"succeeded"}),
        )
        .unwrap();
    for msg in journal.model_history(None).unwrap() {
        assert_eq!(msg.content, text);
    }
}

#[test]
fn a_corrupt_session_does_not_prevent_new_drafts_or_hide_its_own_failure() {
    let data = tempfile::tempdir().unwrap();
    let sessions = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let time = at("2026-11-24T08:00:00Z");
    let broken = sessions.open(None, Some("original"), time).unwrap();
    fs::write(broken.path(), "incomplete").unwrap();
    let id = broken.id();
    drop(broken);
    assert!(sessions.stage(None, Some("another"), time).is_ok());
    assert!(sessions.stage(Some(&id), None, time).is_err());
    assert!(sessions.stage(None, Some("original"), time).is_err());
}

#[test]
fn historical_activity_exposes_each_terminal_error_once() {
    use atlas_agentic::conversations::ConversationStore;
    let data = tempfile::tempdir().unwrap();
    let store = ConversationStore::at(data.path().into());
    let sessions = SessionStore::new(data.path(), ObservabilityConfig::default().session).unwrap();
    let journal = store
        .stage_session(&sessions, None, None, at("2026-11-24T08:00:00Z"))
        .unwrap();
    for reason in ["tool quota exceeded", "provider unavailable"] {
        let turn = journal.start_turn("continue").unwrap();
        journal
            .record(&turn, "response_accepted", json!({}))
            .unwrap();
        if reason == "provider unavailable" {
            journal
                .record(&turn, "model_error", json!({"error":reason}))
                .unwrap();
        }
        journal
            .record(
                &turn,
                "turn_finished",
                json!({"status":"failed","error":reason}),
            )
            .unwrap();
    }
    let saved = store.load(&journal.id()).unwrap();
    for (activity, reason) in saved
        .activities
        .iter()
        .zip(["tool quota exceeded", "provider unavailable"])
    {
        assert_eq!(
            activity
                .records
                .iter()
                .filter(|r| r.summary.contains(reason))
                .count(),
            1
        );
    }
}
