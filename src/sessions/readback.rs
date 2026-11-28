//! Owner-filtered immutable evidence pages; cursors never select another journal.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[derive(Clone)]
pub(crate) struct ReadEvent {
    pub sequence: u64,
    pub kind: String,
    pub turn_id: String,
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub agent_run_id: Option<String>,
    pub truncated: bool,
    pub content: String,
}
pub(crate) struct ReadSnapshot {
    pub scope_digest: String,
    pub last_sequence: u64,
    pub events: Vec<ReadEvent>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReadArgs {
    start_sequence: Option<u64>,
    end_sequence_exclusive: Option<u64>,
    cursor: Option<Cursor>,
    #[serde(default = "default_max_chars")]
    max_chars: usize,
}
fn default_max_chars() -> usize {
    16000
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Cursor {
    scope_digest: String,
    start_sequence: u64,
    end_sequence_exclusive: u64,
    sequence: u64,
    byte_offset: usize,
}
impl ReadArgs {
    pub fn parse(value: &Value) -> Result<Self, String> {
        let args: Self = serde_json::from_value(value.clone())
            .map_err(|_| "Invalid read_session_events arguments")?;
        if args.max_chars == 0
            || args.max_chars > 16000
            || args.start_sequence == Some(0)
            || args
                .start_sequence
                .zip(args.end_sequence_exclusive)
                .is_some_and(|(a, b)| b <= a)
        {
            return Err(
                "Session read requires an increasing sequence range and maxChars 1–16000".into(),
            );
        }
        Ok(args)
    }
    pub(crate) fn bounds(&self, last_sequence: u64) -> Result<(u64, u64, u64), String> {
        let start = self
            .start_sequence
            .or_else(|| self.cursor.as_ref().map(|c| c.start_sequence))
            .unwrap_or(1);
        let end = self
            .end_sequence_exclusive
            .or_else(|| self.cursor.as_ref().map(|c| c.end_sequence_exclusive))
            .unwrap_or(last_sequence.max(start).saturating_add(1));
        if end <= start {
            return Err("Invalid session evidence range".into());
        }
        Ok((
            start,
            end,
            self.cursor.as_ref().map_or(start, |c| c.sequence),
        ))
    }
    pub fn page(&self, snapshot: &ReadSnapshot) -> Result<Value, String> {
        let (start, end, sequence) = self.bounds(snapshot.last_sequence)?;
        if let Some(cursor) = &self.cursor {
            if cursor.scope_digest != snapshot.scope_digest
                || cursor.start_sequence != start
                || cursor.end_sequence_exclusive != end
                || cursor.sequence < start
                || cursor.sequence >= end
            {
                return Err("Session evidence cursor belongs to another scope or range".into());
            }
        }
        let offset = self.cursor.as_ref().map_or(0, |c| c.byte_offset);
        let Some(event) = snapshot
            .events
            .iter()
            .find(|e| e.sequence >= sequence && e.sequence < end)
        else {
            return Ok(
                json!({"event":null,"nextCursor":null,"unavailable":true,"unavailableRanges":[{"start":sequence,"endExclusive":end}],"notice":"No readable persisted evidence in this range; missing, expired or outside the frozen grant"}),
            );
        };
        if offset > event.content.len()
            || !event.content.is_char_boundary(offset)
            || (event.sequence != sequence && offset != 0)
        {
            return Err("Invalid session evidence byte cursor".into());
        }
        let rest = &event.content[offset..];
        let length = rest
            .char_indices()
            .nth(self.max_chars)
            .map_or(rest.len(), |(offset, _)| offset);
        let fragment = &rest[..length];
        let next_offset = offset + length;
        let next_sequence = if next_offset < event.content.len() {
            Some((event.sequence, next_offset))
        } else {
            snapshot
                .events
                .iter()
                .find(|e| e.sequence > event.sequence && e.sequence < end)
                .map(|e| (e.sequence, 0))
        };
        let cursor = next_sequence.map(|(sequence, byte_offset)| Cursor {
            scope_digest: snapshot.scope_digest.clone(),
            start_sequence: start,
            end_sequence_exclusive: end,
            sequence,
            byte_offset,
        });
        let mut unavailable = Vec::new();
        if event.sequence > sequence {
            unavailable.push(json!({"start":sequence,"endExclusive":event.sequence}));
        }
        if next_offset == event.content.len() {
            let after = event.sequence.saturating_add(1);
            let next = next_sequence.map_or(end, |(sequence, _)| sequence);
            if next > after {
                unavailable.push(json!({"start":after,"endExclusive":next}));
            }
        }
        Ok(
            json!({"unavailableRanges":unavailable,"event":{"sequence":event.sequence,"kind":event.kind,"turnId":event.turn_id,"timestamp":event.timestamp,"agentRunId":event.agent_run_id,
            "content":fragment,"format":"json-text-fragment","byteOffset":offset,"nextByteOffset":next_offset,
            "totalBytes":event.content.len(),"completeEvent":offset==0 && next_offset==event.content.len(),"truncated":event.truncated},
            "nextCursor":cursor,"unavailable":false,"historicalData":true}),
        )
    }
}
