use super::{bytes_digest, Frontier, Item, Node};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

struct LiveFields<'a> {
    outputs: HashMap<&'a str, &'a Item>,
    work: HashMap<&'a str, Vec<&'a Item>>,
    nodes: HashMap<&'a str, &'a Node>,
    emitted: HashSet<&'a str>,
    manifest: Vec<Value>,
}
impl<'a> LiveFields<'a> {
    fn new(src: &'a [Item], turn: &str, frontier: &'a Frontier) -> Self {
        let mut outputs = HashMap::new();
        let mut work = HashMap::<_, Vec<_>>::new();
        for item in src.iter().filter(|i| i.turn == turn) {
            match item.part.as_str() {
                "/output" if item.kind == "context_evidence" => {
                    outputs.insert(item.id.as_str(), item);
                }
                "/arguments" | "/success"
                    if matches!(item.kind.as_str(), "tool_call" | "tool_result") =>
                {
                    work.entry(item.work.as_str()).or_default().push(item);
                }
                _ => {}
            }
        }
        let nodes = frontier
            .view
            .roots
            .iter()
            .flat_map(|n| n.source_item_ids.iter().map(move |id| (id.as_str(), n)))
            .collect();
        Self {
            outputs,
            work,
            nodes,
            emitted: HashSet::new(),
            manifest: vec![],
        }
    }
    fn field(&mut self, row: &mut Value, key: &str, item: &Item) -> bool {
        if let Some(node) = self.nodes.get(item.id.as_str()) {
            row[key] = if self.emitted.insert(&node.id) {
                json!({"type":"historical_atlas_summary","nodeId":node.id,"summary":node.summary.visible()})
            } else {
                json!({"historicalSummaryRef":node.id})
            };
            return true;
        }
        let raw = &row[key];
        let hash = if key == "output" {
            let Some(output) = raw.as_str() else {
                return false;
            };
            bytes_digest(output.as_bytes())
        } else {
            bytes_digest(raw.to_string().as_bytes())
        };
        let mut receipt = item.selection.clone().unwrap_or_else(|| json!({}));
        if item.expected_hash.as_deref() != Some(&hash) {
            if key != "output" {
                return false;
            }
            receipt["mode"] = json!("omission_marker");
        } else if receipt["mode"].is_null() {
            receipt["mode"] = json!("selected");
        }
        receipt["itemId"] = json!(item.id);
        receipt["sha256"] = json!(hash);
        receipt["eventSequence"] = json!(item.sequence);
        receipt["field"] = json!(item.part);
        self.manifest.push(receipt);
        false
    }
    fn row(&mut self, row: &mut Value) -> bool {
        let Some(item) = row["source_item_id"]
            .as_str()
            .and_then(|id| self.outputs.get(id))
            .copied()
        else {
            return false;
        };
        let mut changed = false;
        // A work unit normally has only two additional fields. Their nodes may
        // differ when a steering input or pinned outcome bisects this unit.
        for related in self
            .work
            .get(item.work.as_str())
            .cloned()
            .unwrap_or_default()
        {
            let key = if related.part == "/arguments" {
                "args"
            } else {
                "success"
            };
            changed |= self.field(row, key, related);
        }
        let omitted = row["output"].as_str().is_some_and(|s| {
            Some(bytes_digest(s.as_bytes()).as_str()) != item.expected_hash.as_deref()
        });
        if omitted
            && item
                .selection
                .as_ref()
                .is_some_and(|s| s["executionStatus"] == "failed")
            && item.error_anchor.is_none()
        {
            // Without a separate exact error, dropping the failed body would lose
            // the only authoritative account. Charge the restored body to preflight.
            if let Some(offset) = item.selected_offset {
                row["output"] = json!(&item.message.content[offset..]);
                changed = true;
            }
        }
        changed |= self.field(row, "output", item);
        let marker = self
            .manifest
            .last()
            .is_some_and(|r| r["itemId"] == item.id && r["mode"] == "omission_marker");
        if marker || self.nodes.contains_key(item.id.as_str()) {
            if let Some(s) = &item.selection {
                if s["executionId"].is_string() {
                    row["selectedExecution"] = json!({"executionId":s["executionId"],"revision":s["revision"],
                        "executionStatus":s["executionStatus"],"startCursor":s["startCursor"],"nextCursor":s["nextCursor"],"sourceNextCursor":s["sourceNextCursor"]});
                    changed = true;
                }
            }
            if let Some(anchor) = &item.error_anchor {
                row["unresolvedError"] = json!(anchor);
                changed = true;
            }
        }
        changed
    }
    fn envelope(&mut self, env: &mut Value, depth: usize) -> bool {
        if depth > 3 {
            return false;
        }
        match env["type"].as_str() {
            Some("tool_results") => {
                let mut changed = false;
                if let Some(rows) = env["tool_results"].as_array_mut() {
                    for row in rows {
                        changed |= self.row(row);
                    }
                }
                changed
            }
            Some("live_user_input" | "protocol_repair") => {
                let key = if env["type"] == "live_user_input" {
                    "continuation"
                } else {
                    "pending_request"
                };
                let Some(mut inner) = env[key]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                else {
                    return false;
                };
                if self.envelope(&mut inner, depth + 1) {
                    env[key] = json!(inner.to_string());
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }
}
pub(super) fn render(
    input: &str,
    turn: Option<&str>,
    src: &[Item],
    frontier: &Frontier,
) -> Result<(String, Vec<Value>), String> {
    let Some(turn) = turn else {
        return Ok((input.into(), vec![]));
    };
    let Ok(mut env) = serde_json::from_str::<Value>(input) else {
        return Ok((input.into(), vec![]));
    };
    let mut live = LiveFields::new(src, turn, frontier);
    let mut changed = live.envelope(&mut env, 0);
    if env["type"] == "live_user_input" && env["latest_user_messages"].is_array() {
        let mut timeline = Vec::new();
        let mut seen = HashSet::new();
        let raw: HashSet<_> = live
            .manifest
            .iter()
            .filter_map(|r| r["itemId"].as_str())
            .collect();
        for item in src.iter().filter(|i| i.turn == turn) {
            if item.kind == "user_input_accepted" {
                if let Some(id) = &item.input_id {
                    timeline.push(json!({"userInputId":id}));
                }
            } else if let Some(node) = live
                .nodes
                .get(item.id.as_str())
                .filter(|n| live.emitted.contains(n.id.as_str()))
            {
                if seen.insert(&node.id) {
                    timeline.push(json!({"nodeId":node.id}));
                }
            } else if raw.contains(item.id.as_str()) {
                timeline.push(json!({"sourceItemId":item.id}));
            }
        }
        env["logicalOrder"] = json!(timeline);
        if let Some(mut inner) = env["continuation"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            if inner["type"] == "tool_results"
                && inner["original_user_request"] == env["original_user_request"]
            {
                inner
                    .as_object_mut()
                    .expect("typed envelope")
                    .remove("original_user_request");
                env["continuation"] = json!(inner.to_string());
            }
        } else if env["continuation"] == env["original_user_request"] {
            env["continuation"] = Value::Null;
        }
        changed = true;
    }
    Ok((
        if changed {
            env.to_string()
        } else {
            input.into()
        },
        live.manifest,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::compaction::checkpoint::Node;
    use crate::sessions::{projection, SessionEvent};
    fn event(seq: u64, kind: &str, data: Value) -> SessionEvent {
        SessionEvent {
            session_id: Default::default(),
            turn_id: "turn".into(),
            sequence: seq,
            kind: kind.into(),
            version: 1,
            timestamp: chrono::Utc::now(),
            data,
            truncated: false,
        }
    }
    #[test]
    fn omitted_failed_page_keeps_its_exact_error_and_native_revision_without_receipting_body() {
        let src=projection::source_items(&[event(1,"context_evidence",json!({
            "sequence":3,"tool":"read_execution","success":true,"errorAnchor":"E_FAIL  exact","output":"saved page",
            "selection":{"executionId":"x","revision":6,"executionStatus":"failed","nextCursor":12,"sha256":bytes_digest(b"saved page")}
        }))]).unwrap();
        let id = src.iter().find(|i| i.part == "/output").unwrap().id.clone();
        let raw=json!({"type":"tool_results","tool_results":[{"source_item_id":id,"tool":"read_execution","args":{},"success":true,"output":"[older page omitted]"}]}).to_string();
        let (sent, receipts) = render(&raw, Some("turn"), &src, &Frontier::default()).unwrap();
        let value: Value = serde_json::from_str(&sent).unwrap();
        assert_eq!(value["tool_results"][0]["unresolvedError"], "E_FAIL  exact");
        assert_eq!(value["tool_results"][0]["selectedExecution"]["revision"], 6);
        assert_eq!(
            value["tool_results"][0]["selectedExecution"]["executionStatus"],
            "failed"
        );
        assert_eq!(receipts[0]["mode"], "omission_marker");
        assert_ne!(receipts[0]["sha256"], bytes_digest(b"saved page"));
        assert!(!sent.contains("saved page"));
    }
    #[test]
    fn separate_nodes_for_arguments_and_output_straddle_steering_without_raw_duplicates() {
        let src = projection::source_items(&[
            event(
                1,
                "tool_call",
                json!({"tool":"probe","sequence":0,"arguments":"{\"key\":\"secret-old-body\"}"}),
            ),
            event(
                2,
                "user_input_accepted",
                json!({"input":{"id":"steer","content":"amendment"}}),
            ),
            event(
                3,
                "tool_result",
                json!({"sequence":0,"tool":"probe","success":true,"summary":"worked"}),
            ),
            event(
                4,
                "context_evidence",
                json!({"sequence":0,"tool":"probe","success":true,"output":"result body"}),
            ),
        ])
        .unwrap();
        let node = |i: &Item, label: &str| {
            Node::new(std::slice::from_ref(i),&[],serde_json::from_value(json!({
            "intent":[{"text":label,"sources":[i.id],"evidence":"reported"}],"constraints":[],"decisions":[],"actions":[],"verification":[],"unresolved":[],"remaining":[],"references":[i.id],"requiredFactIds":i.fact.iter().collect::<Vec<_>>()
        })).unwrap()).unwrap()
        };
        let mut frontier = Frontier::default();
        frontier.view.roots = vec![
            node(&src[0], "arguments summarized"),
            node(&src[3], "output summarized"),
        ];
        let args = serde_json::json!({"key":"secret-old-body"});
        let inner=json!({"type":"tool_results","tool_results":[{"source_item_id":src[3].id,"tool":"probe","args":args,"success":true,"output":"result body"}]}).to_string();
        let env=json!({"type":"live_user_input","latest_user_messages":[{"id":"steer","content":"amendment"}],"continuation":inner}).to_string();
        let (actual, manifest) = render(&env, Some("turn"), &src, &frontier).unwrap();
        assert!(actual.contains("arguments summarized") && actual.contains("output summarized"));
        assert!(!actual.contains("secret-old-body") && !actual.contains("result body"));
        let body: Value = serde_json::from_str(&actual).unwrap();
        let timeline = body["logicalOrder"].as_array().unwrap();
        assert_eq!(
            timeline.first().unwrap()["nodeId"],
            frontier.view.roots[0].id
        );
        assert_eq!(timeline[1]["userInputId"], "steer");
        assert_eq!(
            timeline.last().unwrap()["nodeId"],
            frontier.view.roots[1].id
        );
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0]["itemId"], src[2].id);
    }
}
