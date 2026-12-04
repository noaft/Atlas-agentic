//! RAM-only cycle identities. Omission never mutates source events or receipts.
use super::Item;
use crate::sessions::SessionEvent;
use std::collections::HashMap;
#[derive(Default)]
pub(crate) struct CycleIndex {
    starts: HashMap<String, u64>,
    current: HashMap<(String, String), (u64, Option<String>)>,
    work: HashMap<String, u64>,
    events: HashMap<u64, u64>,
}
impl CycleIndex {
    pub fn observe(&mut self, e: &SessionEvent) {
        let owner = e.data["agentRunId"].as_str().unwrap_or("root");
        let scope = (e.turn_id.clone(), owner.to_owned());
        let call = e.data["callId"].as_str();
        let work = e.data["sequence"]
            .as_u64()
            .map(|sequence| format!("{}/{owner}/tool-{sequence}", e.turn_id));
        let cycle = match e.kind.as_str() {
            "turn_started" => {
                self.starts.insert(e.turn_id.clone(), e.sequence);
                None
            }
            "response_accepted" => {
                self.current
                    .insert(scope.clone(), (e.sequence, call.map(str::to_owned)));
                Some(e.sequence)
            }
            "model_reasoning" => {
                let cycle = self
                    .current
                    .get(&scope)
                    .filter(|(_, id)| call.is_some() && id.as_deref() == call)
                    .map(|(seq, _)| *seq)
                    .unwrap_or(e.sequence);
                self.current
                    .insert(scope.clone(), (cycle, call.map(str::to_owned)));
                Some(cycle)
            }
            "tool_call" => {
                let cycle = self
                    .current
                    .get(&scope)
                    .map(|(seq, _)| *seq)
                    .or_else(|| self.starts.get(&e.turn_id).copied())
                    .unwrap_or(e.sequence);
                if let Some(work) = work {
                    self.work.insert(work, cycle);
                }
                Some(cycle)
            }
            "context_evidence" | "tool_result" | "tool_denied" | "tool_started"
            | "approval_requested" => work.and_then(|w| self.work.get(&w).copied()),
            "assistant" | "assistant_final" | "wakeup" => {
                self.current.get(&scope).map(|(seq, _)| *seq)
            }
            _ => None,
        };
        if let Some(cycle) = cycle {
            self.events.insert(e.sequence, cycle);
        }
    }
    pub fn stamp(&self, items: &mut [Item]) {
        for item in items {
            item.cycle = self.events.get(&item.sequence).copied();
        }
    }
}
/// Only compaction owns this decision; normal inference never invokes it.
pub(super) fn mark(items: &mut [Item], enabled: bool) {
    if !enabled {
        return;
    }
    let mut latest = HashMap::<String, u64>::new();
    for item in items.iter().filter(|i| i.kind == "model_reasoning") {
        if let Some(cycle) = item.cycle {
            latest
                .entry(item.owner.clone())
                .and_modify(|n| *n = (*n).max(cycle))
                .or_insert(cycle);
        }
    }
    for item in items {
        let Some(last) = latest.get(&item.owner) else {
            continue;
        };
        if item.cycle == Some(*last) {
            // Keep the latest thinking and tools belonging to it outside generation.
            item.pinned = true;
        } else if item.kind == "model_reasoning" && item.cycle.is_some_and(|c| c < *last) {
            item.mask_for_compact = true;
            item.pinned = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn event(sequence: u64, kind: &str, data: serde_json::Value) -> SessionEvent {
        SessionEvent {
            version: 1,
            session_id: crate::conversations::ConversationId::new(),
            turn_id: "turn".into(),
            sequence,
            timestamp: chrono::Utc::now(),
            kind: kind.into(),
            data,
            truncated: false,
        }
    }
    #[test]
    fn latest_reasoning_tools_and_delayed_results_keep_their_originating_cycle() {
        let events = vec![
            event(1, "turn_started", json!({"input":"task"})),
            event(2, "response_accepted", json!({"callId":"a"})),
            event(3, "model_reasoning", json!({"callId":"a","content":"OLD"})),
            event(
                4,
                "tool_call",
                json!({"sequence":0,"tool":"probe","arguments":{}}),
            ),
            event(5, "response_accepted", json!({"callId":"b"})),
            event(
                6,
                "model_reasoning",
                json!({"callId":"b","content":"LATEST"}),
            ),
            event(
                7,
                "tool_call",
                json!({"sequence":1,"tool":"probe","arguments":{}}),
            ),
            event(
                8,
                "context_evidence",
                json!({"sequence":0,"tool":"probe","success":true,"output":"LATE"}),
            ),
        ];
        let mut items = crate::sessions::projection::source_items(&events).unwrap();
        mark(&mut items, true);
        assert!(
            items
                .iter()
                .find(|i| i.sequence == 3)
                .unwrap()
                .mask_for_compact
        );
        assert!(items.iter().find(|i| i.sequence == 6).unwrap().pinned);
        assert!(items.iter().find(|i| i.sequence == 7).unwrap().pinned);
        let late = items.iter().find(|i| i.sequence == 8).unwrap();
        assert_eq!(late.cycle, Some(2));
        assert!(!late.mask_for_compact);
    }
}
