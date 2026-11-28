use super::{
    io, ContextCursor, SessionDocument, SessionDocumentRef, SessionEvent, SessionMetadata,
};
use crate::{
    conversations::{ConversationId, ConversationMetadata},
    observability::SessionConfig,
};
use chrono::{DateTime, FixedOffset};
use serde_json::{json, Value};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
struct State {
    metadata: SessionMetadata,
    events: Vec<SessionEvent>,
    error: Option<String>,
    persistent: bool,
    appended_bytes: usize,
}
#[derive(Clone)]
pub struct SessionJournal {
    path: PathBuf,
    store: super::SessionStore,
    state: Arc<Mutex<State>>,
    _leases: Arc<(File, Option<File>)>,
}
impl SessionJournal {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage(
        store: super::SessionStore,
        path: PathBuf,
        id: ConversationId,
        first: DateTime<FixedOffset>,
        draft_hash: Option<String>,
        document: Option<SessionDocument>,
        leases: (File, Option<File>),
    ) -> Result<Self, String> {
        let legacy = path.with_extension("");
        if path.is_file() && legacy.exists() {
            let root = store.root.join(&store.config.directory);
            let _lease = super::legacy::lease(&root, &legacy)?;
            let published = document.as_ref().ok_or("Missing published session")?;
            let prior = super::legacy::read(
                &legacy,
                &store.config,
                &id,
                published.metadata.first_sent_at,
            )?;
            if !published.events.starts_with(&prior.events) {
                return Err(
                    "Legacy session differs from its converted JSON; both copies retained".into(),
                );
            }
        }
        let mut doc = document.unwrap_or_else(|| SessionDocument {
            version: 2,
            events: Vec::new(),
            metadata: SessionMetadata {
                version: 1,
                id,
                first_sent_at: first,
                last_sequence: 0,
                active_turn: None,
                last_finished_turn: None,
                context_cursor: Default::default(),
                conversation: None,
                draft_hash: None,
            },
        });
        if let Some(hash) = draft_hash {
            if doc
                .metadata
                .draft_hash
                .as_ref()
                .is_some_and(|existing| existing != &hash)
            {
                return Err("Session is owned by another draft".into());
            }
            doc.metadata.draft_hash = Some(hash);
        }
        let interrupted = doc.metadata.active_turn.clone();
        let journal = Self {
            path,
            store,
            state: Arc::new(Mutex::new(State {
                metadata: doc.metadata,
                events: doc.events,
                error: None,
                persistent: false,
                appended_bytes: 0,
            })),
            _leases: Arc::new(leases),
        };
        if let Some(turn) = interrupted {
            journal.record(&turn,"turn_recovered",json!({"status":"interrupted","reason":"Previous writer exited before completing this turn"}))?;
        }
        Ok(journal)
    }
    pub fn is_persistent(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.persistent)
    }
    pub fn activate(&self) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| "Session state unavailable")?;
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        if !state.persistent {
            if let Err(error) = self.publish(&state.metadata, &state.events) {
                state.error = Some(error.clone());
                return Err(error);
            }
            state.persistent = true;
        }
        Ok(())
    }
    pub fn set_conversation_metadata(
        &self,
        mut metadata: ConversationMetadata,
    ) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| "Session state unavailable")?;
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        if state.metadata.id != metadata.id {
            return Err("Conversation metadata belongs to another session".into());
        }
        let mut title = json!(metadata.title);
        crate::diagnostics::redact_artifact(&mut title);
        metadata.title = title
            .as_str()
            .ok_or("Invalid conversation title")?
            .to_owned();
        let mut candidate = state.metadata.clone();
        candidate.conversation = Some(metadata);
        candidate.conversation =
            Some(super::projection::conversation(&candidate, &state.events)?.metadata);
        if state.persistent {
            if let Err(error) = self.publish(&candidate, &state.events) {
                state.error = Some(error.clone());
                return Err(error);
            }
        }
        state.metadata = candidate;
        Ok(())
    }
    pub fn snapshot_events(&self) -> Result<Vec<SessionEvent>, String> {
        Ok(self
            .state
            .lock()
            .map_err(|_| "Session state unavailable")?
            .events
            .clone())
    }
    pub fn conversation(&self) -> Result<crate::conversations::Conversation, String> {
        let state = self.state.lock().map_err(|_| "Session state unavailable")?;
        super::projection::conversation(&state.metadata, &state.events)
    }
    pub fn model_history(
        &self,
        exclude_turn: Option<&str>,
    ) -> Result<Vec<crate::conversations::ConversationMessage>, String> {
        let state = self.state.lock().map_err(|_| "Session state unavailable")?;
        super::projection::model_history(&state.events, exclude_turn)
    }

    fn publish(&self, metadata: &SessionMetadata, events: &[SessionEvent]) -> Result<(), String> {
        let parent = self.path.parent().ok_or("Missing session directory")?;
        let root = self.store.root.join(&self.store.config.directory);
        let relative = parent
            .strip_prefix(&root)
            .map_err(|_| "Invalid session storage path")?;
        io::directory(&root, relative)?;
        let document = SessionDocumentRef {
            version: 2,
            metadata,
            events,
        };
        if serde_json::to_vec_pretty(&document)
            .map_err(|_| "Could not encode session JSON")?
            .len()
            .saturating_add(1)
            > self.store.config.max_session_bytes
        {
            return Err("Session JSON exceeds configured size limit".into());
        }
        io::write(
            &self.path,
            &document,
            self.store.config.sync_each_event,
            self.store.publisher.as_ref(),
        )
    }
    pub(crate) fn belongs_to(&self, root: &Path) -> bool {
        self.store.root == root
    }
    pub fn id(&self) -> ConversationId {
        self.state
            .lock()
            .expect("session state")
            .metadata
            .id
            .clone()
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn metadata(&self) -> Result<SessionMetadata, String> {
        Ok(self
            .state
            .lock()
            .map_err(|_| "Session state unavailable")?
            .metadata
            .clone())
    }
    pub fn check(&self) -> Result<(), String> {
        match &self
            .state
            .lock()
            .map_err(|_| "Session state unavailable")?
            .error
        {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
    pub fn start_turn(&self, input: &str) -> Result<String, String> {
        if self.metadata()?.active_turn.is_some() {
            return Err("Session already has an active turn".into());
        }
        let turn = uuid::Uuid::new_v4().to_string();
        self.record(&turn, "turn_started", json!({"input":input}))?;
        Ok(turn)
    }
    pub fn finish_turn(&self, turn: &str, status: &str) -> Result<(), String> {
        if !["succeeded", "failed", "stopped"].contains(&status) {
            return Err("Invalid session turn status".into());
        }
        self.record(turn, "turn_finished", json!({"status":status}))?;
        Ok(())
    }
    pub fn prepare_context(
        &self,
        turn: &str,
        mut cursor: ContextCursor,
        data: Value,
    ) -> Result<(), String> {
        cursor.prepared_event = None;
        self.record(
            turn,
            "context_prepared",
            json!({"cursor":cursor,"selection":data}),
        )?;
        Ok(())
    }
    pub fn record(&self, turn: &str, kind: &str, mut data: Value) -> Result<u64, String> {
        let mut state = self.state.lock().map_err(|_| "Session state unavailable")?;
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        let result: Result<u64, String> = (|| {
            crate::diagnostics::redact_artifact(&mut data);
            if !matches!(
                kind,
                "turn_started" | "user_input_accepted" | "assistant" | "legacy_message"
            ) {
                redact_embedded(&mut data, 0);
            }
            let protect_text = matches!(
                kind,
                "turn_started"
                    | "user_input_accepted"
                    | "assistant"
                    | "legacy_message"
                    | "legacy_activity"
                    | "saved_activity"
            );
            let truncated = !protect_text && bound(&mut data, self.store.config.max_text_chars);
            let sequence = state
                .metadata
                .last_sequence
                .checked_add(1)
                .ok_or("Session sequence exhausted")?;
            let event = SessionEvent {
                version: 1,
                session_id: state.metadata.id.clone(),
                turn_id: turn.into(),
                sequence,
                timestamp: chrono::Utc::now(),
                kind: kind.into(),
                data,
                truncated,
            };
            let bytes =
                serde_json::to_vec_pretty(&event).map_err(|_| "Could not encode session event")?;
            if bytes.len().saturating_add(1) > self.store.config.max_event_bytes {
                return Err("Session event exceeds configured byte limit".into());
            }
            let appended_bytes = state.appended_bytes.saturating_add(bytes.len());
            if !state.persistent && appended_bytes > self.store.config.max_session_bytes {
                return Err("Staged session exceeds configured size limit".into());
            }
            let mut candidate = state.metadata.clone();
            apply(&mut candidate, &event)?;
            if let Some(metadata) = candidate.conversation.as_mut() {
                let interrupted_row = super::projection::interrupted_close(&event)
                    && !state
                        .events
                        .iter()
                        .rev()
                        .take_while(|e| e.kind != "turn_started")
                        .any(|e| {
                            e.turn_id == event.turn_id
                                && e.data.get("agentRunId").is_none()
                                && matches!(e.kind.as_str(), "assistant" | "assistant_final")
                                && e.data["status"] != "superseded"
                        });
                if interrupted_row || super::projection::message(&event)?.is_some() {
                    metadata.message_count = metadata.message_count.saturating_add(1);
                }
                metadata.updated_at = metadata.updated_at.max(event.timestamp);
            }
            state.events.push(event.clone());
            if state.persistent || matches!(kind, "response_accepted" | "tool_call") {
                if let Err(error) = self.publish(&candidate, &state.events) {
                    state.events.pop();
                    return Err(error);
                }
                state.persistent = true;
            }
            state.metadata = candidate;
            state.appended_bytes = appended_bytes;
            let _trace = crate::diagnostics::session_trace(&event.session_id.to_string(), turn);
            crate::diagnostics::event(
                "DEBUG",
                "session.event",
                json!({"sessionId":event.session_id,"turnId":turn,"sequence":sequence,"kind":kind,"truncated":truncated,"callId":event.data.get("callId"),"model":event.data.get("model"),"tool":event.data.get("tool"),"agentRunId":event.data.get("agentRunId"),"usage":event.data.get("usage")}),
            );
            Ok(sequence)
        })();
        if let Err(error) = &result {
            state.error = Some(error.clone());
        }
        result
    }
    pub fn events(&self) -> Result<Vec<SessionEvent>, String> {
        let metadata = self.metadata()?;
        let document: SessionDocument = io::read(&self.path, self.store.config.max_session_bytes)?;
        validate(
            &document,
            &self.store.config,
            &metadata.id,
            metadata.first_sent_at,
        )?;
        Ok(document.events)
    }
}
fn apply(metadata: &mut SessionMetadata, event: &SessionEvent) -> Result<(), String> {
    if event.version != 1
        || event.session_id != metadata.id
        || event.sequence != metadata.last_sequence + 1
    {
        return Err("Session event sequence or identity is invalid".into());
    }
    let late_child_completion = event.kind == "child_run_finished"
        && metadata.active_turn.is_none()
        && metadata.last_finished_turn.as_deref() == Some(&event.turn_id);
    if !matches!(
        event.kind.as_str(),
        "turn_started" | "legacy_message" | "legacy_activity"
    ) && !late_child_completion
        && metadata.active_turn.as_deref() != Some(&event.turn_id)
    {
        return Err("Session event belongs to another turn".into());
    }
    match event.kind.as_str() {
        "turn_started" => {
            if metadata.active_turn.is_some() {
                return Err("Overlapping session turns".into());
            }
            metadata.active_turn = Some(event.turn_id.clone());
        }
        "turn_finished" | "turn_recovered" => {
            if metadata.active_turn.as_deref() != Some(&event.turn_id) {
                return Err("Session turn identity is invalid".into());
            }
            metadata.active_turn = None;
            metadata.last_finished_turn = Some(event.turn_id.clone());
        }
        "context_prepared" => {
            let mut cursor: ContextCursor = serde_json::from_value(event.data["cursor"].clone())
                .map_err(|_| "Invalid session context cursor")?;
            cursor.prepared_event = Some(event.sequence);
            metadata.context_cursor = cursor;
        }
        _ => {}
    }
    metadata.last_sequence = event.sequence;
    Ok(())
}
pub(super) fn validate(
    document: &SessionDocument,
    config: &SessionConfig,
    id: &ConversationId,
    first: DateTime<FixedOffset>,
) -> Result<SessionMetadata, String> {
    let mut metadata = document.metadata.clone();
    if document.version != 2
        || metadata.version != 1
        || metadata.conversation.as_ref().is_some_and(|m| m.id != *id)
        || metadata.id != *id
        || metadata.first_sent_at != first
    {
        return Err("Session metadata does not match its identity".into());
    }
    metadata.last_sequence = 0;
    metadata.active_turn = None;
    metadata.last_finished_turn = None;
    metadata.context_cursor = Default::default();
    for event in &document.events {
        if serde_json::to_vec_pretty(event)
            .map_err(|_| "Could not encode session event")?
            .len()
            .saturating_add(1)
            > config.max_event_bytes
        {
            return Err("Session event exceeds configured byte limit".into());
        }
        apply(&mut metadata, event)?;
    }
    Ok(metadata)
}
fn bound(value: &mut Value, limit: usize) -> bool {
    match value {
        Value::String(text) if text.chars().count() > limit => {
            *text = text.chars().take(limit).collect();
            true
        }
        Value::Object(fields) => {
            let mut truncated = false;
            for (key, value) in fields {
                if [
                    "apikey",
                    "api_key",
                    "authorization",
                    "password",
                    "secret",
                    "token",
                    "access_token",
                    "refresh_token",
                ]
                .contains(&key.to_ascii_lowercase().as_str())
                {
                    *value = json!("[redacted]");
                } else {
                    truncated |= bound(value, limit);
                }
            }
            truncated
        }
        Value::Array(values) => {
            let mut truncated = false;
            for value in values {
                truncated |= bound(value, limit);
            }
            truncated
        }
        _ => false,
    }
}

fn redact_embedded(value: &mut Value, depth: usize) -> bool {
    match value {
        Value::String(text)
            if depth < 16
                && (text.trim_start().starts_with('{') || text.trim_start().starts_with('[')) =>
        {
            if let Ok(mut parsed) = serde_json::from_str::<Value>(text) {
                if redact_embedded(&mut parsed, depth + 1) {
                    if let Ok(redacted) = serde_json::to_string(&parsed) {
                        *text = redacted;
                        return true;
                    }
                }
            }
            false
        }
        Value::Object(fields) => {
            let mut changed = false;
            for (key, value) in fields {
                if [
                    "apikey",
                    "api_key",
                    "authorization",
                    "password",
                    "secret",
                    "token",
                    "access_token",
                    "refresh_token",
                ]
                .contains(&key.to_ascii_lowercase().as_str())
                {
                    *value = json!("[redacted]");
                    changed = true;
                } else {
                    changed |= redact_embedded(value, depth);
                }
            }
            changed
        }
        Value::Array(values) => {
            let mut changed = false;
            for value in values {
                changed |= redact_embedded(value, depth);
            }
            changed
        }
        _ => false,
    }
}
