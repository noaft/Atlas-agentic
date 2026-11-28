//! Dated session documents own chat metadata and the ordered journal.
pub mod compaction;
pub(crate) mod context;
mod events;
mod io;
mod legacy;
mod projection;
pub(crate) mod readback;
mod store;
pub(crate) mod trace;
mod writer;
use crate::conversations::ConversationId;
use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use store::SessionStore;
pub use writer::SessionJournal;
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContextCursor {
    pub history_message_start: usize,
    pub checkpoint_id: Option<String>,
    pub prepared_event: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionMetadata {
    pub version: u32,
    pub id: ConversationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<crate::conversations::ConversationMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_hash: Option<String>,
    pub first_sent_at: DateTime<FixedOffset>,
    pub last_sequence: u64,
    pub active_turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_operation: Option<String>,
    #[serde(default)]
    pub last_finished_turn: Option<String>,
    pub context_cursor: ContextCursor,
}
impl SessionMetadata {
    pub(crate) fn authority_fingerprint(&self) -> String {
        compaction::digest(&(
            &self.id,
            &self.active_turn,
            self.conversation
                .as_ref()
                .map(|m| (&m.workspace_path, m.permission_mode)),
        ))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionEvent {
    pub version: u32,
    pub session_id: ConversationId,
    pub turn_id: String,
    pub sequence: u64,
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub data: Value,
    pub truncated: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionDocument {
    version: u32,
    metadata: SessionMetadata,
    events: Vec<SessionEvent>,
}

#[derive(Serialize)]
struct SessionDocumentRef<'a> {
    version: u32,
    metadata: &'a SessionMetadata,
    events: &'a [SessionEvent],
}
