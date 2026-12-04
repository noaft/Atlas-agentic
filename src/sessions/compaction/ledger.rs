use super::{digest, EventCompactionPolicy};
use crate::{
    conversations::ConversationMessage,
    sessions::{projection, SessionEvent},
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub(crate) struct Item {
    fingerprint: std::cell::OnceCell<String>,
    pub id: String,
    pub sequence: u64,
    pub turn: String,
    pub part: String,
    pub work: String,
    pub owner: String,
    pub message: ConversationMessage,
    pub kind: String,
    pub fact: Option<String>,
    pub pinned: bool,
    pub mask_protected: bool,
    pub cycle: Option<u64>,
    pub input_id: Option<String>,
    pub error_anchor: Option<String>,
    pub selected_offset: Option<usize>,
    pub selection: Option<Value>,
    pub expected_hash: Option<String>,
    pub provenance: &'static str,
}
impl Item {
    pub(crate) fn new(e: &SessionEvent, part: &str, message: ConversationMessage) -> Self {
        let id = format!("{}:{part}:v1", e.sequence);
        let work = work(e);
        let fact = match (e.kind.as_str(), part) {
            ("context_evidence", "/output") => Some(format!(
                "{id}:selected:{}:revision={}",
                if e.data["success"] == true {
                    "succeeded"
                } else {
                    "failed"
                },
                e.data["revision"]
            )),
            ("tool_result", "/success") => Some(format!(
                "{id}:{}",
                if e.data["success"] == true {
                    "succeeded"
                } else {
                    "failed"
                }
            )),
            ("child_run_started", _) => {
                Some(format!("{id}:child-started:{}", e.data["agentRunId"]))
            }
            ("child_run_finished", _) => Some(format!(
                "{id}:child-{}:{}",
                e.data["status"], e.data["agentRunId"]
            )),
            ("tool_denied", _) => Some(format!("{id}:denied")),
            ("tool_started", _) => Some(format!("{id}:unknown")),
            ("legacy_activity" | "saved_activity", _) => e
                .data
                .pointer(part)
                .and_then(|r| r["outcome"].as_str())
                .map(|outcome| format!("{id}:{outcome}")),
            _ => None,
        };
        Self {
            fingerprint: Default::default(),
            expected_hash: e.data.pointer(part).map(|v| {
                super::bytes_digest(
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string())
                        .as_bytes(),
                )
            }),
            selected_offset: if part == "/output" {
                e.data["output"]
                    .as_str()
                    .filter(|s| message.content.ends_with(s))
                    .map(|s| message.content.len() - s.len())
            } else {
                None
            },
            error_anchor: e.data["errorAnchor"].as_str().map(str::to_owned),
            input_id: e.data["input"]
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            selection: e.data.get("selection").cloned(),
            id,
            sequence: e.sequence,
            turn: e.turn_id.clone(),
            part: part.into(),
            work,
            owner: e.data["agentRunId"].as_str().unwrap_or("root").to_owned(),
            message,
            kind: e.kind.clone(),
            fact,
            pinned: false,
            mask_protected: false,
            cycle: None,
            provenance: "historical",
        }
    }
    pub fn fingerprint(&self) -> String {
        self.fingerprint
            .get_or_init(|| {
                digest(&(
                    &self.id,
                    &self.turn,
                    &self.work,
                    &self.message,
                    &self.fact,
                    &self.selection,
                    &self.expected_hash,
                ))
            })
            .clone()
    }
}
fn work(e: &SessionEvent) -> String {
    format!(
        "{}/{}/{}",
        e.turn_id,
        e.data["agentRunId"].as_str().unwrap_or("root"),
        e.data["sequence"]
            .as_u64()
            .map(|n| format!("tool-{n}"))
            .unwrap_or_else(|| format!("event-{}", e.sequence))
    )
}
pub(crate) fn items(
    events: &[SessionEvent],
    active: Option<&str>,
    policy: &EventCompactionPolicy,
) -> Result<Vec<Item>, String> {
    let mut src = projection::source_items(events)?;
    let mut ledger = Ledger::default();
    for e in events {
        ledger.observe(e);
    }
    ledger.mark_context_pins(events, active, policy, &mut src);
    Ok(src)
}
#[derive(Default)]
pub(super) struct Ledger {
    prepared: HashMap<String, HashSet<String>>,
    accepted: HashMap<String, (String, HashSet<String>)>,
    acknowledged: HashSet<(String, String)>,

    interrupted_turns: HashSet<String>,
    sealed: Vec<String>,
    successful: HashSet<String>,
    terminals: HashSet<String>,
    receipts: HashMap<String, String>,
    native_turns: HashSet<String>,
    ended_children: HashSet<String>,
}
impl Ledger {
    pub fn observe(&mut self, e: &SessionEvent) {
        match e.kind.as_str() {
            "turn_finished" | "turn_recovered" => {
                self.sealed.retain(|t| t != &e.turn_id);
                self.sealed.push(e.turn_id.clone());
                if e.data["status"] == "succeeded" {
                    self.successful.insert(e.turn_id.clone());
                }
            }
            "legacy_message"
                if e.data["message"]["role"] == "assistant"
                    && !self.sealed.contains(&e.turn_id) =>
            {
                self.sealed.push(e.turn_id.clone());
                self.successful.insert(e.turn_id.clone());
            }
            "legacy_activity" | "saved_activity" if e.data["activity"]["interrupted"] == true => {
                self.interrupted_turns.insert(e.turn_id.clone());
            }
            "tool_result" | "tool_denied" => {
                self.terminals.insert(work(e));
            }
            "turn_context" if e.data["projectionPolicyVersion"] == 1 => {
                self.native_turns.insert(e.turn_id.clone());
            }
            "child_run_finished" => {
                if let Some(id) = e.data["agentRunId"].as_str() {
                    self.ended_children.insert(id.to_owned());
                }
            }
            "context_prepared" if e.data.get("agentRunId").is_none() => {
                let refs = e.data["selection"]["manifest"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(digest)
                    .collect();
                self.prepared.insert(e.turn_id.clone(), refs);
                self.accepted.remove(&e.turn_id);
            }
            "response_accepted" if e.data.get("agentRunId").is_none() => {
                if let (Some(id), Some(refs)) =
                    (e.data["callId"].as_str(), self.prepared.remove(&e.turn_id))
                {
                    self.accepted.insert(e.turn_id.clone(), (id.into(), refs));
                }
            }
            "wakeup_acknowledged" => {
                if let Some(id) = e.data["batchId"].as_str() {
                    self.acknowledged.insert((e.turn_id.clone(), id.to_owned()));
                }
            }
            "context_observed" => {
                let Some((call, refs)) = self.accepted.remove(&e.turn_id) else {
                    return;
                };
                if e.data["callId"].as_str() != Some(&call) {
                    return;
                }
                for r in e.data["manifest"].as_array().into_iter().flatten() {
                    if r["mode"] == "omission_marker" || !refs.contains(&digest(r)) {
                        continue;
                    }
                    if let (Some(id), Some(hash)) = (r["itemId"].as_str(), r["sha256"].as_str()) {
                        self.receipts.insert(id.to_owned(), hash.to_owned());
                    }
                }
            }
            _ => (),
        }
    }
    pub fn mark_context_pins(
        &self,
        events: &[SessionEvent],
        active: Option<&str>,
        policy: &EventCompactionPolicy,
        src: &mut [Item],
    ) {
        let mut safety = policy.clone();
        safety.recent_exchanges = 0;
        safety.recent_work_units = 0;
        self.mark_pins(events, active, &safety, src);
        for item in src.iter_mut() {
            item.mask_protected = item.pinned;
        }
        self.mark_pins(events, active, policy, src);
    }
    pub fn mark_pins(
        &self,
        events: &[SessionEvent],
        active: Option<&str>,
        policy: &EventCompactionPolicy,
        src: &mut [Item],
    ) {
        let tail: HashSet<_> = self
            .sealed
            .iter()
            .rev()
            .take(policy.recent_exchanges)
            .map(String::as_str)
            .collect();
        let mut recent_work = Vec::new();
        for i in src.iter_mut() {
            let e = &events[i.sequence as usize - 1];
            let observed = self
                .receipts
                .get(i.id.as_str())
                .is_some_and(|hash| Some(hash.as_str()) == i.expected_hash.as_deref());
            let legacy = !self.native_turns.contains(i.turn.as_str())
                && !self.interrupted_turns.contains(&i.turn)
                && self.successful.contains(i.turn.as_str());
            if observed {
                i.provenance = "accepted";
            } else if legacy {
                i.provenance = "legacy_unknown";
            }
            let active = Some(i.turn.as_str()) == active;
            let utterance = matches!(
                i.kind.as_str(),
                "legacy_message"
                    | "assistant"
                    | "assistant_final"
                    | "turn_started"
                    | "user_input_accepted"
            );
            i.pinned = match i.kind.as_str() {
                "tool_started" | "tool_denied" | "model_error" | "turn_recovered"
                | "turn_finished" => true,
                "wakeup" => !self.acknowledged.contains(&(
                    i.turn.clone(),
                    e.data["batch_id"].as_str().unwrap_or_default().into(),
                )),
                "approval_requested" => !self.terminals.contains(&i.work),
                "tool_call" => !self.terminals.contains(&i.work) || (!observed && !legacy),
                "tool_result" => e.data["success"] != true || (!observed && !legacy),
                "context_evidence" => {
                    i.part == "/errorAnchor"
                        || !observed
                        || e.data["success"] != true
                        || !self.terminals.contains(&i.work)
                        || matches!(
                            e.data["selection"]["executionStatus"].as_str(),
                            Some("running" | "cancelling" | "queued" | "cancelled" | "interrupted")
                        )
                        || (e.data["selection"]["executionStatus"] == "failed"
                            && i.error_anchor.is_none())
                }
                "legacy_activity" | "saved_activity" => {
                    i.fact
                        .as_ref()
                        .is_some_and(|f| f.ends_with(":failed") || f.ends_with(":denied"))
                        || !legacy
                }
                "child_run_finished" if e.data["status"] != "succeeded" => true,
                "progress" | "model_reasoning" if active => true,
                "user_input_accepted" => true,
                _ => {
                    utterance && (active || tail.contains(i.turn.as_str()))
                        || (!legacy && !self.successful.contains(i.turn.as_str()))
                }
            };
            if e.data["agentRunId"]
                .as_str()
                .is_some_and(|r| !self.ended_children.contains(r))
            {
                i.pinned = true;
            }
            if active && observed && !recent_work.contains(&i.work) {
                recent_work.push(i.work.clone());
            }
        }
        let recent: HashSet<_> = recent_work
            .iter()
            .rev()
            .take(policy.recent_work_units)
            .collect();
        for i in src.iter_mut() {
            i.pinned |= recent.contains(&i.work);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversations::ConversationId;
    use serde_json::json;
    fn entry(seq: u64, kind: &str, data: Value) -> SessionEvent {
        SessionEvent {
            version: 1,
            session_id: ConversationId::new(),
            turn_id: "t".into(),
            sequence: seq,
            timestamp: chrono::Utc::now(),
            kind: kind.into(),
            data,
            truncated: false,
        }
    }
    #[test]
    fn invented_receipt_and_omission_marker_cannot_unpin_selected_evidence() {
        let mut events = vec![
            entry(1, "turn_started", json!({"input":"task"})),
            entry(
                2,
                "tool_result",
                json!({"sequence":0,"tool":"work","success":true,"summary":"done"}),
            ),
            entry(
                3,
                "context_evidence",
                json!({"sequence":0,"tool":"work","success":true,"output":"real body"}),
            ),
        ];
        let receipt = json!({"itemId":"3:/output:v1","sha256":super::super::bytes_digest(b"real body"),"mode":"selected"});
        let policy = EventCompactionPolicy {
            recent_work_units: 0,
            ..Default::default()
        };
        let pinned = |e: &[SessionEvent]| {
            items(e, Some("t"), &policy)
                .unwrap()
                .into_iter()
                .find(|i| i.id == "3:/output:v1")
                .unwrap()
                .pinned
        };
        events.push(entry(
            4,
            "context_observed",
            json!({"callId":"never sent","manifest":[receipt]}),
        ));
        assert!(pinned(&events));
        events.push(entry(
            5,
            "context_prepared",
            json!({"selection":{"manifest":[receipt]}}),
        ));
        events.push(entry(6, "response_accepted", json!({"callId":"actual"})));
        events.push(entry(
            7,
            "context_observed",
            json!({"callId":"actual","manifest":[receipt]}),
        ));
        assert!(!pinned(&events));
        let marker = json!({"itemId":"3:/output:v1","sha256":super::super::bytes_digest(b"omitted"),"mode":"omission_marker"});
        events.push(entry(
            8,
            "context_prepared",
            json!({"selection":{"manifest":[marker]}}),
        ));
        events.push(entry(9, "response_accepted", json!({"callId":"later"})));
        events.push(entry(
            10,
            "context_observed",
            json!({"callId":"later","manifest":[marker]}),
        ));
        assert!(!pinned(&events));
    }
    #[test]
    fn acknowledged_wakeup_releases_metadata_but_unknown_work_and_approval_remain_pins() {
        let mut events = vec![
            entry(1, "turn_started", json!({"input":"task"})),
            entry(
                2,
                "tool_call",
                json!({"sequence":1,"tool":"one","arguments":"{}"}),
            ),
            entry(
                3,
                "approval_requested",
                json!({"sequence":1,"request":{"id":"approval"}}),
            ),
            entry(4, "tool_started", json!({"sequence":2,"tool":"two"})),
            entry(5, "wakeup", json!({"batch_id":"b","events":[]})),
        ];
        let pinned = |e: &[SessionEvent]| {
            items(e, Some("t"), &Default::default())
                .unwrap()
                .into_iter()
                .filter(|i| i.pinned)
                .map(|i| i.kind)
                .collect::<Vec<_>>()
        };
        assert!(pinned(&events).contains(&"approval_requested".into()));
        assert!(pinned(&events).contains(&"wakeup".into()));
        events.push(entry(6, "wakeup_acknowledged", json!({"batchId":"b"})));
        assert!(!pinned(&events).contains(&"wakeup".into()));
        assert!(pinned(&events).contains(&"tool_started".into()));
    }
}
