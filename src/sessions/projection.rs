//! Reconstruct display and model history without executing any recorded action.
use super::{compaction::Item, SessionEvent, SessionMetadata};
use crate::conversations::{
    ActivityCollector, ActivityTurn, Conversation, ConversationMessage, MessageRole,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

fn text<'a>(data: &'a Value, key: &str) -> &'a str {
    data[key].as_str().unwrap_or_default()
}

pub(super) fn message(event: &SessionEvent) -> Result<Option<ConversationMessage>, String> {
    if event.data.get("agentRunId").is_some() {
        return Ok(None);
    }
    let (role, content, created_at) = match event.kind.as_str() {
        "legacy_message" => {
            return serde_json::from_value(event.data["message"].clone())
                .map(Some)
                .map_err(|_| "Invalid imported message".into())
        }
        "turn_started" => (
            MessageRole::User,
            event.data["input"].as_str(),
            event.data["createdAt"].as_str(),
        ),
        "user_input_accepted" => (
            MessageRole::User,
            event.data["input"]["content"].as_str(),
            event.data["input"]["createdAt"].as_str(),
        ),
        "assistant" if text(&event.data, "status") != "superseded" => {
            (MessageRole::Assistant, event.data["content"].as_str(), None)
        }
        "assistant_final" => (MessageRole::Assistant, event.data["content"].as_str(), None),
        _ => return Ok(None),
    };
    Ok(content.map(|content| ConversationMessage {
        role,
        content: content.into(),
        created_at: created_at
            .and_then(|v| v.parse::<DateTime<Utc>>().ok())
            .unwrap_or(event.timestamp),
    }))
}

// Import overlays carry the exact historical text and timestamps from old
// sidecars. Their anchors preserve tool ordering in an existing journal.
fn ordered(events: &[SessionEvent]) -> Vec<&SessionEvent> {
    let mut inserts = BTreeMap::<u64, Vec<&SessionEvent>>::new();
    let mut replaced = HashSet::new();
    for e in events
        .iter()
        .filter(|e| matches!(e.kind.as_str(), "legacy_message" | "legacy_activity"))
    {
        if let Some(anchor) = e.data["beforeSequence"].as_u64() {
            inserts.entry(anchor).or_default().push(e);
        }
        if let Some(seq) = e.data["replaceSequence"].as_u64() {
            replaced.insert(seq);
        }
    }
    let mut ordered = Vec::with_capacity(events.len());
    for e in events {
        if let Some(batch) = inserts.remove(&e.sequence) {
            ordered.extend(batch);
        }
        if !replaced.contains(&e.sequence) && e.data.get("beforeSequence").is_none() {
            ordered.push(e);
        }
    }
    ordered.extend(inserts.into_values().flatten());
    ordered
}

#[derive(Default)]
struct DisplayTurn {
    collector: ActivityCollector,
    record_times: Vec<DateTime<Utc>>,
    saved: Option<ActivityTurn>,
    summary: Option<Value>,
    assistant: Option<usize>,
    interrupted: bool,
    include: bool,
}

pub(super) fn interrupted_close(e: &SessionEvent) -> bool {
    matches!(e.kind.as_str(), "turn_finished" | "turn_recovered")
        && matches!(
            text(&e.data, "status"),
            "failed" | "stopped" | "interrupted"
        )
}

pub(super) fn conversation(
    metadata: &SessionMetadata,
    events: &[SessionEvent],
) -> Result<Conversation, String> {
    let mut metadata = metadata
        .conversation
        .clone()
        .ok_or_else(|| format!("conversation not found: {}", metadata.id))?;
    let mut messages = Vec::new();
    let mut turns = HashMap::<&str, DisplayTurn>::new();
    for e in ordered(events) {
        if e.data.get("agentRunId").is_some() {
            continue;
        }
        let turn = turns.entry(&e.turn_id).or_default();
        if let Some(msg) = message(e)? {
            if msg.role == MessageRole::Assistant {
                turn.assistant = Some(messages.len());
                turn.interrupted |= matches!(text(&e.data, "status"), "failed" | "stopped");
            }
            messages.push(msg);
        }
        let d = &e.data;
        let count = turn.collector.records().len();
        match e.kind.as_str() {
            "saved_activity" | "legacy_activity" => {
                turn.saved = Some(
                    serde_json::from_value(d["activity"].clone())
                        .map_err(|_| "Invalid saved activity")?,
                );
                turn.include = true;
            }
            "turn_summary" => {
                turn.summary = Some(d.clone());
                turn.include = true;
            }
            "thinking" => {
                turn.collector.status("Thinking");
                turn.include = true;
            }
            "progress" => {
                turn.collector.progress(text(d, "message"));
                turn.include = true;
            }
            "tool_call" => {
                turn.collector
                    .tool_requested_sanitized(text(d, "tool"), render(&d["arguments"]));
                turn.include = true;
            }
            "tool_denied" => {
                turn.collector.tool_denied(text(d, "tool"));
                turn.include = true;
            }
            "tool_result" => {
                turn.collector.tool_finished(
                    text(d, "tool"),
                    d["success"] == true,
                    text(d, "summary"),
                    text(d, "details"),
                );
                turn.include = true;
            }
            "model_error" => {
                turn.collector
                    .status(format!("Model request failed: {}", text(d, "error")));
                turn.include = true;
            }
            _ if interrupted_close(e) => {
                if let Some(reason) = d["error"].as_str().filter(|s| !s.trim().is_empty()) {
                    let previous = format!("Model request failed: {reason}");
                    if !turn
                        .collector
                        .records()
                        .iter()
                        .any(|r| r.summary == previous)
                    {
                        turn.collector
                            .status(format!("Turn {}: {reason}", text(d, "status")));
                    }
                }
                turn.interrupted = true;
                turn.include = true;
                if turn.assistant.is_none() {
                    turn.assistant = Some(messages.len());
                    messages.push(ConversationMessage {
                        role: MessageRole::Assistant,
                        content: String::new(),
                        created_at: e.timestamp,
                    });
                }
            }
            _ => {}
        }
        if turn.collector.records().len() != count {
            turn.record_times.push(e.timestamp);
        }
    }
    let mut activities = Vec::new();
    for (id, turn) in turns {
        let Some(index) = turn.assistant else {
            continue;
        };
        if !turn.include {
            continue;
        }
        let mut activity = turn.saved.unwrap_or_else(|| {
            let mut activity = turn.collector.into_turn(id, index);
            for (record, time) in activity.records.iter_mut().zip(turn.record_times) {
                record.created_at = time;
            }
            activity
        });
        if let Some(d) = turn.summary {
            activity.duration_ms = d["durationMs"].as_u64();
            activity.usage =
                serde_json::from_value(d["usage"].clone()).map_err(|_| "Invalid session usage")?;
            activity.interrupted |= d["interrupted"] == true;
        }
        activity.assistant_message_index = index;
        activity.interrupted |= turn.interrupted;
        activities.push(activity);
    }
    activities.sort_by_key(|t| t.assistant_message_index);
    metadata.message_count = messages.len();
    Ok(Conversation {
        metadata,
        messages,
        activities,
        memory: None,
    })
}

fn render(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}

// Old sidecars recorded one activity batch per exchange. Reinsert its
// ordered evidence before the next later steering input, or the final answer.
// The original user message always precedes activity: old writers sometimes
// gave it the timestamp of the first supplement rather than the actual send.
fn legacy_evidence(
    events: &[&SessionEvent],
    live_tools: &HashSet<&str>,
) -> Result<HashMap<u64, Vec<Item>>, String> {
    // Store only row identity and steering time; transcript text is copied
    // into the actual request exactly once by the normal message projection.
    let mut rows = HashMap::<&str, Vec<(u64, Option<DateTime<Utc>>)>>::new();
    for e in events.iter().filter(|e| e.kind == "legacy_message") {
        let raw = &e.data["message"];
        let steer = if raw["role"] == "user" {
            Some(
                raw["created_at"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or("Invalid imported message timestamp")?,
            )
        } else {
            None
        };
        rows.entry(&e.turn_id)
            .or_default()
            .push((e.sequence, steer));
    }
    let mut before = HashMap::<u64, Vec<Item>>::new();
    for e in events
        .iter()
        .filter(|e| e.kind == "legacy_activity" && !live_tools.contains(e.turn_id.as_str()))
    {
        let Some(messages) = rows.get(e.turn_id.as_str()) else {
            continue;
        };
        let Some((_, following)) = messages.split_first() else {
            continue;
        };
        if following.is_empty() {
            continue;
        }
        let activity: ActivityTurn = serde_json::from_value(e.data["activity"].clone())
            .map_err(|_| "Invalid imported activity")?;
        let mut index = 0;
        for (part, record) in activity.records.into_iter().enumerate() {
            while index + 1 < following.len()
                && following[index]
                    .1
                    .is_some_and(|time| time <= record.created_at)
            {
                index += 1;
            }
            let content = format!(
                "[Historical Atlas activity] {} {} {}",
                record.summary,
                record.arguments.unwrap_or_default(),
                record.details.unwrap_or_default()
            );
            before
                .entry(following[index].0)
                .or_default()
                .push(Item::new(
                    e,
                    &format!("/activity/records/{part}"),
                    ConversationMessage {
                        role: MessageRole::Assistant,
                        content,
                        created_at: record.created_at,
                    },
                ));
        }
    }
    Ok(before)
}

pub(super) fn model_history(
    events: &[SessionEvent],
    exclude_turn: Option<&str>,
) -> Result<Vec<ConversationMessage>, String> {
    Ok(super::compaction::Frontier::default()
        .render(&source_items(events)?, exclude_turn)
        .0)
}

pub(super) fn source_items(events: &[SessionEvent]) -> Result<Vec<Item>, String> {
    let events = ordered(events);
    // Tool sequence numbers are scoped to each run and turn, including children.
    let key = |e: &SessionEvent| {
        (
            e.turn_id.clone(),
            text(&e.data, "agentRunId").to_owned(),
            e.data["sequence"].as_u64(),
            text(&e.data, "tool").to_owned(),
        )
    };
    let completed = events
        .iter()
        .filter(|e| matches!(e.kind.as_str(), "tool_result" | "tool_denied"))
        .map(|e| key(e))
        .collect::<HashSet<_>>();
    let live_tools = events
        .iter()
        .filter(|e| e.kind == "tool_call")
        .map(|e| e.turn_id.as_str())
        .collect::<HashSet<_>>();
    let selected: HashSet<_> = events
        .iter()
        .filter(|e| e.kind == "context_evidence")
        .map(|e| key(e))
        .collect();
    let mut old_evidence = legacy_evidence(&events, &live_tools)?;
    let incomplete = events
        .iter()
        .filter(|e| {
            matches!(e.kind.as_str(), "saved_activity" | "legacy_activity")
                && e.data["activity"]["interrupted"] == true
        })
        .map(|e| e.turn_id.as_str())
        .collect::<HashSet<_>>();
    let mut history = Vec::new();
    for e in &events {
        if let Some(records) = old_evidence.remove(&e.sequence) {
            history.extend(records);
        }
        if let Some(mut msg) = message(e)? {
            if msg.role == MessageRole::Assistant
                && (matches!(text(&e.data, "status"), "failed" | "stopped")
                    || incomplete.contains(e.turn_id.as_str()))
            {
                msg.content.insert_str(
                    0,
                    "[Interrupted assistant response: this partial text is incomplete.]\n",
                );
            }
            let part = match e.kind.as_str() {
                "legacy_message" => "/message/content",
                "user_input_accepted" => "/input/content",
                "turn_started" => "/input",
                _ => "/content",
            };
            history.push(Item::new(e, part, msg));
            continue;
        }
        let d = &e.data;
        let historical = |body: String| ConversationMessage {
            role: MessageRole::Assistant,
            content: format!(
                "[Historical Atlas activity{}{}] {body}",
                d["agentRunId"]
                    .as_str()
                    .map(|id| format!(", child run {id}"))
                    .unwrap_or_default(),
                if e.truncated {
                    " [truncated evidence]"
                } else {
                    ""
                }
            ),
            created_at: e.timestamp,
        };
        if e.kind == "context_evidence" {
            if let Some(anchor) = d["errorAnchor"].as_str() {
                history.push(Item::new(
                    e,
                    "/errorAnchor",
                    historical(format!("Unresolved error: {anchor}")),
                ));
            }
            history.push(Item::new(
                e,
                "/output",
                historical(text(d, "output").into()),
            ));
            continue;
        }
        if e.kind == "saved_activity" && !live_tools.contains(e.turn_id.as_str()) {
            let activity: ActivityTurn = serde_json::from_value(d["activity"].clone())
                .map_err(|_| "Invalid saved activity")?;
            for (index, record) in activity.records.into_iter().enumerate() {
                history.push(Item::new(
                    e,
                    &format!("/activity/records/{index}"),
                    historical(format!(
                        "{} {} {}",
                        record.summary,
                        record.arguments.unwrap_or_default(),
                        record.details.unwrap_or_default()
                    )),
                ));
            }
            continue;
        }
        let part = match e.kind.as_str() {
            "tool_call" => "/arguments",
            "approval_requested" => "/request",
            "tool_started" => "/tool",
            "child_run_started" => "/agentRunId",
            "assistant" | "model_reasoning" => "/content",
            "tool_result" => "/success",
            "tool_denied" => "/summary",
            "model_error" => "/error",
            "progress" => "/message",
            "wakeup" => "",
            "saved_activity" => "/activity/records",
            _ => "/status",
        };
        let body = match e.kind.as_str() {
            "model_reasoning" => format!(
                "Prior model reasoning (not an action or verified outcome): {}",
                text(d, "content")
            ),
            "progress" => format!(
                "Atlas progress (not a completed action): {}",
                text(d, "message")
            ),
            "approval_requested" => format!("Approval requested for {}", render(&d["request"])),
            "tool_call" => format!(
                "Tool request {} with arguments {}",
                text(d, "tool"),
                render(&d["arguments"])
            ),
            "tool_started" if !completed.contains(&key(e)) => format!(
                "{} started; its outcome is unknown. No completion was recorded.",
                text(d, "tool")
            ),
            "child_run_started" => format!("Child run {} started", text(d, "agentRunId")),
            "child_run_finished" => format!(
                "Child run {} finished with status {}",
                text(d, "agentRunId"),
                text(d, "status")
            ),
            "assistant" if d["agentRunId"].is_string() && d["status"] != "superseded" => {
                format!("Child reported: {}", text(d, "content"))
            }
            "tool_denied" => format!("{} was denied: {}", text(d, "tool"), text(d, "summary")),
            "tool_result" => format!(
                "{} {} (success={}): {}",
                text(d, "tool"),
                if d["success"] == true {
                    "succeeded"
                } else {
                    "failed"
                },
                d["success"],
                text(d, "summary")
            ),
            "model_error" => format!("Model request failed: {}", text(d, "error")),
            "wakeup" => format!("Execution update: {}", d),
            "turn_recovered" => "Turn interrupted before completion.".into(),
            "turn_finished" if matches!(text(d, "status"), "failed" | "stopped") => {
                format!("Turn {}. {}", text(d, "status"), text(d, "error"))
            }
            _ => continue,
        };
        history.push(Item::new(e, part, historical(body)));
        if e.kind == "tool_result" && !selected.contains(&key(e)) && !text(d, "details").is_empty()
        {
            history.push(Item::new(
                e,
                "/details",
                historical(text(d, "details").into()),
            ));
        }
    }
    let mut cycles = super::compaction::masking::CycleIndex::default();
    for event in events {
        cycles.observe(event);
    }
    cycles.stamp(&mut history);
    Ok(history)
}
