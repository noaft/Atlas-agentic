//! Copy exact legacy messages into the staged journal. Old sidecars remain readable.
use super::*;
use crate::conversations::MessageRole;
use crate::sessions::SessionEvent;
use std::collections::{HashMap, HashSet};

pub(super) fn legacy_authority(
    journal: &SessionJournal,
) -> Result<(Option<PathBuf>, Option<PermissionMode>), String> {
    let events = journal.snapshot_events()?;
    let Some(context) = events
        .iter()
        .rfind(|e| e.kind == "turn_context" && e.data.get("agentRunId").is_none())
    else {
        return Ok((None, None));
    };
    if context.truncated {
        return Err("The stored legacy workspace or permission context was truncated".into());
    }
    let workspace: Option<PathBuf> = serde_json::from_value(context.data["workspacePath"].clone())
        .map_err(|_| "Invalid legacy workspace path")?;
    if workspace.as_deref().is_some_and(|p| !p.is_absolute()) {
        return Err("Legacy workspace path is not absolute".into());
    }
    let mode = serde_json::from_value(context.data["permissionMode"].clone())
        .map_err(|_| "Invalid legacy permission mode")?;
    Ok((workspace, mode))
}

pub(super) fn history(journal: &SessionJournal, old: Conversation) -> Result<(), String> {
    let events = journal.snapshot_events()?;
    let commits: HashMap<_, _> = events
        .iter()
        .filter(|e| e.kind == "conversation_committed")
        .filter_map(|e| {
            Some((
                usize::try_from(e.data["messageCount"].as_u64()?).ok()?,
                e.turn_id.as_str(),
            ))
        })
        .collect();
    let mut grouped: HashMap<&str, Vec<&SessionEvent>> = HashMap::new();
    let mut turn_order = Vec::new();
    for e in &events {
        if e.data.get("agentRunId").is_some() {
            continue;
        }
        if e.kind == "turn_started" {
            turn_order.push(e.turn_id.as_str());
        }
        grouped.entry(&e.turn_id).or_default().push(e);
    }
    let mut used = commits.values().copied().collect::<HashSet<_>>();
    let mut start = 0;
    for end in 1..=old.messages.len() {
        let last = &old.messages[end - 1];
        if last.role != MessageRole::Assistant && end != old.messages.len() {
            continue;
        }
        let activity = old
            .activities
            .iter()
            .find(|a| a.assistant_message_index == end - 1);
        let messages = &old.messages[start..end];
        let matched = match commits.get(&end) {
            Some(id) => Some(*id),
            None => unmarked_turn(&turn_order, &grouped, &used, messages, activity)?,
        };
        if let Some(id) = matched {
            used.insert(id);
        }
        let turn = matched
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let anchored = matched
            .and_then(|id| grouped.get(id))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let fallback = anchored
            .last()
            .map(|e| e.sequence)
            .or_else(|| {
                events
                    .iter()
                    .find(|e| e.kind == "turn_started" && e.timestamp > last.created_at)
                    .map(|e| e.sequence)
            })
            .unwrap_or(events.len() as u64 + 1);
        let mut users = anchored
            .iter()
            .filter(|e| matches!(e.kind.as_str(), "turn_started" | "user_input_accepted"));
        for message in &old.messages[start..end] {
            let original = match message.role {
                MessageRole::User => users.next().copied(),
                MessageRole::Assistant => anchored
                    .iter()
                    .find(|e| {
                        matches!(e.kind.as_str(), "assistant" | "assistant_final")
                            && e.data["status"] != "superseded"
                    })
                    .copied(),
            };
            let sequence = original.map(|e| e.sequence);
            let before = sequence.unwrap_or(fallback);
            if message.role == MessageRole::Assistant {
                if let Some(activity) = activity {
                    journal.record(
                        &turn,
                        "legacy_activity",
                        json!({"activity":activity,"beforeSequence":before}),
                    )?;
                }
            }
            journal.record(
                &turn,
                "legacy_message",
                json!({"message":message,"replaceSequence":sequence,"beforeSequence":before}),
            )?;
        }
        start = end;
    }
    journal.set_conversation_metadata(old.metadata)
}

// Earlier writers could save a sidecar and exit before recording its commit.
fn unmarked_turn<'a>(
    turns: &[&'a str],
    grouped: &HashMap<&'a str, Vec<&SessionEvent>>,
    used: &HashSet<&str>,
    messages: &[ConversationMessage],
    activity: Option<&ActivityTurn>,
) -> Result<Option<&'a str>, String> {
    let saved_at = messages
        .last()
        .ok_or("Missing legacy transcript range")?
        .created_at;
    let mut matches = Vec::new();
    let mut plausible_earlier_attempt = false;
    for (index, &id) in turns.iter().enumerate() {
        let events = &grouped[id];
        if used.contains(id) || !matches_history(events, messages, activity) {
            continue;
        }
        let start = events.first().ok_or("Missing legacy turn start")?.timestamp;
        let finish = events
            .iter()
            .find(|e| e.kind == "turn_finished")
            .map(|e| e.timestamp)
            .or_else(|| turns.get(index + 1).map(|next| grouped[next][0].timestamp));
        // Sidecar assistant times were assigned when the exchange was saved.
        // Old transcripts can contain genuine identical turns predating tracing.
        if start <= saved_at {
            plausible_earlier_attempt = true;
            if finish.is_none_or(|time| saved_at <= time) {
                matches.push(id);
            }
        }
    }
    match matches.as_slice() {
        [] if !plausible_earlier_attempt => Ok(None),
        [id] => Ok(Some(*id)),
        _ => Err(
            "Legacy conversation import is ambiguous. The saved exchange and timestamps do not identify one unmarked attempt. Original files were retained."
                .into(),
        ),
    }
}

fn matches_history(
    events: &[&SessionEvent],
    messages: &[ConversationMessage],
    activity: Option<&ActivityTurn>,
) -> bool {
    if events.iter().any(|e| {
        (e.kind == "turn_finished" || e.kind == "assistant") && e.data["status"] == "failed"
    }) {
        return false;
    }
    if let Some(activity) = activity {
        let stopped = events.iter().any(|e| {
            matches!(e.kind.as_str(), "assistant" | "turn_finished")
                && e.data["status"] == "stopped"
                || e.kind == "assistant_final" && e.data["interrupted"] == true
        });
        if stopped != activity.interrupted {
            return false;
        }
    }
    let mut original = messages.iter();
    for e in events {
        let (role, text) = match e.kind.as_str() {
            "turn_started" => (MessageRole::User, e.data["input"].as_str()),
            "user_input_accepted" => (MessageRole::User, e.data["input"]["content"].as_str()),
            "assistant" | "assistant_final" if e.data["status"] != "superseded" => {
                (MessageRole::Assistant, e.data["content"].as_str())
            }
            _ => continue,
        };
        let (Some(text), Some(message)) = (text, original.next()) else {
            return false;
        };
        if e.kind == "user_input_accepted"
            && e.data["input"]["createdAt"]
                .as_str()
                .and_then(|t| t.parse::<chrono::DateTime<Utc>>().ok())
                .is_some_and(|t| t != message.created_at)
        {
            return false;
        }
        if message.role != role
            || !(message.content == text || e.truncated && message.content.starts_with(text))
        {
            return false;
        }
    }
    original.next().is_none()
}
