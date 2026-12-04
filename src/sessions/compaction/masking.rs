//! RAM-only cycle identities. Omission never mutates source events or receipts.
use super::Item;
use crate::sessions::SessionEvent;
use std::collections::{HashMap, HashSet};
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
pub(super) fn hidden(items: &[Item], enabled: bool) -> HashSet<String> {
    if !enabled {
        return HashSet::new();
    }
    let mut latest = HashMap::<&str, u64>::new();
    for item in items {
        if let Some(cycle) = item.cycle {
            latest
                .entry(&item.owner)
                .and_modify(|n| *n = (*n).max(cycle))
                .or_insert(cycle);
        }
    }
    let protected: HashSet<_> = items
        .iter()
        .filter(|item| {
            item.kind != "model_reasoning"
                && (item.mask_protected
                    || item
                        .selection
                        .as_ref()
                        .is_some_and(|s| s["truncated"] == true)
                    || (item.kind == "context_evidence"
                        && item
                            .selection
                            .as_ref()
                            .is_some_and(|s| s["executionId"].is_string())
                        && item.selected_offset.is_some_and(|offset| {
                            !completed_execution_body(&item.message.content[offset..])
                        })))
        })
        .map(|item| item.work.as_str())
        .collect();
    items
        .iter()
        .filter(|item| {
            let old = item
                .cycle
                .is_some_and(|c| latest.get(item.owner.as_str()).is_some_and(|n| c < *n));
            old && (item.kind == "model_reasoning"
                || (matches!(
                    item.kind.as_str(),
                    "tool_call"
                        | "tool_result"
                        | "context_evidence"
                        | "tool_started"
                        | "approval_requested"
                        | "wakeup"
                ) && !protected.contains(item.work.as_str())))
        })
        .map(|item| item.id.clone())
        .collect()
}

/// A successful evidence read is not proof of successful command execution.
pub(crate) fn completed_execution_body(text: &str) -> bool {
    fn visit(value: &serde_json::Value, depth: usize, terminal: &mut bool) -> bool {
        if depth > 4 || !value.is_object() {
            return true;
        }
        if [
            "running",
            "timed_out",
            "stopped",
            "truncated",
            "selection_truncated",
        ]
        .iter()
        .any(|key| value[*key] == true)
            || value
                .get("error")
                .is_some_and(|e| !e.is_null() && e.as_str() != Some(""))
        {
            return false;
        }
        if let Some(code) = value.get("exit_code") {
            if code.as_i64() != Some(0) {
                return false;
            }
            *terminal = true;
        }
        if let Some(status) = value["status"].as_str() {
            match status {
                "succeeded" | "completed" | "exited" => *terminal = true,
                "failed" | "running" | "queued" | "cancelling" | "cancelled" | "interrupted" => {
                    return false
                }
                _ => {}
            }
        }
        ["result", "execution", "output"]
            .iter()
            .all(|key| visit(&value[*key], depth + 1, terminal))
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let mut terminal = false;
    visit(&value, 0, &mut terminal) && terminal
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn successful_read_does_not_mask_failed_running_or_unknown_execution() {
        assert!(!completed_execution_body(
            &json!({"execution":{"status":"succeeded"},"result":{"exit_code":1}}).to_string()
        ));
        assert!(!completed_execution_body(
            &json!({"execution":{"status":"running"},"result":{"exit_code":0}}).to_string()
        ));
        assert!(!completed_execution_body(
            &json!({"success":true}).to_string()
        ));
        assert!(completed_execution_body(
            &json!({"execution":{"status":"succeeded"},"result":{"exit_code":0,"running":false}})
                .to_string()
        ));
    }
    fn event(seq: u64, kind: &str, data: serde_json::Value) -> SessionEvent {
        SessionEvent {
            version: 1,
            session_id: crate::conversations::ConversationId::new(),
            turn_id: "turn".into(),
            sequence: seq,
            timestamp: chrono::Utc::now(),
            kind: kind.into(),
            data,
            truncated: false,
        }
    }
    #[test]
    fn delayed_results_keep_their_originating_cycle_and_scopes_do_not_clobber_each_other() {
        let events = vec![
            event(1, "turn_started", json!({"input":"task"})),
            event(2, "response_accepted", json!({"callId":"a"})),
            event(3, "model_reasoning", json!({"callId":"a","content":"OLD"})),
            event(
                4,
                "tool_call",
                json!({"sequence":0,"tool":"probe","arguments":{}}),
            ),
            event(
                5,
                "response_accepted",
                json!({"callId":"child-a","agentRunId":"child"}),
            ),
            event(
                6,
                "model_reasoning",
                json!({"callId":"child-a","agentRunId":"child","content":"CHILD"}),
            ),
            event(7, "response_accepted", json!({"callId":"b"})),
            event(8, "model_reasoning", json!({"callId":"b","content":"NEW"})),
            event(
                9,
                "context_evidence",
                json!({"sequence":0,"tool":"probe","success":true,"output":"LATE"}),
            ),
        ];
        let mut items = crate::sessions::projection::source_items(&events).unwrap();
        let old = items.iter().find(|i| i.sequence == 3).unwrap();
        let old_id = old.id.clone();
        let old_cycle = old.cycle;
        assert_eq!(old_cycle, Some(2));
        assert_eq!(
            items.iter().find(|i| i.sequence == 9).unwrap().cycle,
            old_cycle
        );
        items
            .iter_mut()
            .find(|i| i.sequence == 9)
            .unwrap()
            .mask_protected = true;
        let omitted = hidden(&items, true);
        assert!(omitted.contains(&old_id));
        assert!(!omitted.contains(&items.iter().find(|i| i.sequence == 6).unwrap().id));
        assert!(!omitted.contains(&items.iter().find(|i| i.sequence == 4).unwrap().id));
        let (history, ids) =
            super::super::Frontier::default().render_selected(&items, None, &omitted);
        assert!(!ids.contains(&old_id));
        assert!(!history.iter().any(|m| m.content.contains("OLD")));
        assert!(history.iter().any(|m| m.content.contains("LATE")));
    }
}
