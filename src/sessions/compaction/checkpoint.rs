use super::{digest, Item};
use crate::{
    conversations::{ConversationMessage, MessageRole},
    sessions::SessionEvent,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Evidence {
    Observed,
    Reported,
    Proposed,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    pub text: String,
    pub evidence: Evidence,
    pub sources: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StructuredSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_context: Option<super::RecordContext>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_evidence: Vec<serde_json::Value>,
    pub intent: Vec<Claim>,
    pub constraints: Vec<Claim>,
    pub decisions: Vec<Claim>,
    pub actions: Vec<Claim>,
    pub verification: Vec<Claim>,
    pub unresolved: Vec<Claim>,
    pub remaining: Vec<Claim>,
    pub references: Vec<String>,
    pub required_fact_ids: Vec<String>,
}
impl StructuredSummary {
    pub(super) fn from_records(context: super::RecordContext, items: &[Item]) -> Self {
        Self {
            record_context: Some(context),
            native_evidence: native_evidence(items),
            intent: vec![],
            constraints: vec![],
            decisions: vec![],
            actions: vec![],
            verification: vec![],
            unresolved: vec![],
            remaining: vec![],
            references: vec![],
            required_fact_ids: items.iter().filter_map(|i| i.fact.clone()).collect(),
        }
    }
    pub(super) fn visible(&self) -> serde_json::Value {
        match &self.record_context {
            Some(context) => {
                serde_json::json!({"target": context.target, "records": context.records, "nativeStatus": self.required_fact_ids, "executionStatus": self.native_evidence})
            }
            None => serde_json::to_value(self).expect("structured summary"),
        }
    }
    fn validate(&self, items: &[Item]) -> Result<(), String> {
        if let Some(context) = &self.record_context {
            if context.valid()
                && self.native_evidence == native_evidence(items)
                && self.required_fact_ids
                    == items
                        .iter()
                        .filter_map(|i| i.fact.clone())
                        .collect::<Vec<_>>()
                && [
                    &self.intent,
                    &self.constraints,
                    &self.decisions,
                    &self.actions,
                    &self.verification,
                    &self.unresolved,
                    &self.remaining,
                ]
                .iter()
                .all(|v| v.is_empty())
                && self.references.is_empty()
            {
                return Ok(());
            }
            return Err("Invalid compact record context or native facts".into());
        }
        let ids: HashMap<_, _> = items.iter().map(|i| (&i.id, i)).collect();
        let facts: Vec<_> = items.iter().filter_map(|i| i.fact.clone()).collect();
        let refs: HashSet<_> = self.references.iter().collect();
        let claims = [
            &self.intent,
            &self.constraints,
            &self.decisions,
            &self.actions,
            &self.verification,
            &self.unresolved,
            &self.remaining,
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if !self.native_evidence.is_empty()
            || self.required_fact_ids != facts
            || claims.is_empty()
            || refs.is_empty()
            || refs.len() != self.references.len()
            || refs.iter().any(|id| !ids.contains_key(*id))
            || claims.iter().any(|c| {
                c.text.trim().is_empty()
                    || c.sources.is_empty()
                    || c.sources.iter().any(|id| !refs.contains(id))
                    || (c.evidence == Evidence::Observed
                        && !c
                            .sources
                            .iter()
                            .any(|id| ids.get(id).is_some_and(|i| i.fact.is_some())))
            })
        {
            return Err(
                "Structured summary has invalid claims, required facts or source references".into(),
            );
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Range {
    pub start: u64,
    pub end_exclusive: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub level: usize,
    pub children: Vec<String>,
    pub child_digests: Vec<String>,
    pub source_ranges: Vec<Range>,
    pub source_item_ids: Vec<String>,
    pub source_digest: String,
    pub required_fact_ids: Vec<String>,
    pub summary: StructuredSummary,
}
impl Node {
    pub(super) fn new(
        src: &[Item],
        children: &[&Node],
        summary: StructuredSummary,
    ) -> Result<Self, String> {
        summary.validate(src)?;
        if summary.record_context.is_none()
            && children
                .iter()
                .flat_map(|node| node.summary.references.iter())
                .any(|id| !summary.references.contains(id))
        {
            return Err("Merged summary omitted a child reference".into());
        }
        let source_item_ids = src.iter().map(|i| i.id.clone()).collect();
        let required_fact_ids = src.iter().filter_map(|i| i.fact.clone()).collect();
        let mut sequences: Vec<_> = src.iter().map(|i| i.sequence).collect();
        sequences.sort_unstable();
        sequences.dedup();
        let mut source_ranges = Vec::<Range>::new();
        for seq in sequences {
            match source_ranges.last_mut() {
                Some(r) if r.end_exclusive == seq => r.end_exclusive += 1,
                _ => source_ranges.push(Range {
                    start: seq,
                    end_exclusive: seq + 1,
                }),
            }
        }
        Ok(Self {
            id: uuid::Uuid::new_v4().to_string(),
            level: children
                .iter()
                .map(|n| n.level)
                .max()
                .map_or(0, |level| level + 1),
            children: children.iter().map(|n| n.id.clone()).collect(),
            child_digests: children.iter().map(digest).collect(),
            source_ranges,
            source_item_ids,
            source_digest: source_digest(src),
            required_fact_ids,
            summary,
        })
    }
    pub(super) fn render(&self, at: &Item) -> ConversationMessage {
        ConversationMessage {
            role: MessageRole::Assistant,
            created_at: at.message.created_at,
            content: format!(
                "[Historical Atlas summary, level {}]\n{}",
                self.level,
                self.summary.visible()
            ),
        }
    }
}
fn native_evidence(items: &[Item]) -> Vec<serde_json::Value> {
    items.iter().filter_map(|i|i.selection.as_ref().map(|selection|serde_json::json!({"executionId":selection["executionId"],"revision":selection["revision"],"executionStatus":selection["executionStatus"],"owner":i.owner}))).collect()
}

fn source_digest(src: &[Item]) -> String {
    digest(&src.iter().map(Item::fingerprint).collect::<Vec<_>>())
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Checkpoint {
    pub schema_version: u32,
    pub policy_version: u32,
    pub checkpoint_id: String,
    pub operation_id: String,
    pub previous_checkpoint_id: Option<String>,
    pub source_high_watermark: u64,
    pub source_digest: String,
    pub policy: super::EventCompactionPolicy,
    pub owner_agent_run_id: Option<String>,
    pub new_nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masked_reasoning_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_mask_version: Option<u32>,
    pub node_digests: Vec<String>,
    pub root_node_ids: Vec<String>,
    pub trigger: String,
    pub target_reached: bool,
    pub input_before: u64,
    pub input_after: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_budget_reached: Option<bool>,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionView {
    pub checkpoint_id: Option<String>,
    pub roots: Vec<Node>,
    pub warnings: Vec<String>,
    pub input_before: Option<u64>,
    pub input_after: Option<u64>,
    pub target_reached: Option<bool>,
    pub compact_budget_reached: Option<bool>,
    pub last_operation_status: Option<String>,
    pub last_operation_usage: Vec<Option<crate::models::ModelUsage>>,
}
#[derive(Clone, Default)]
pub(crate) struct Frontier {
    pub view: CompactionView,
    nodes: HashMap<String, Node>,
    pub(super) masked_reasoning_ids: HashSet<String>,
}
impl Frontier {
    pub fn load(events: &[SessionEvent], items: &[Item]) -> Self {
        let mut state = Self::default();
        for event in events.iter().filter(|e| e.kind == "compaction_checkpoint") {
            let result = serde_json::from_value::<Checkpoint>(event.data.clone())
                .map_err(|_| "Invalid checkpoint schema".to_string())
                .and_then(|cp| {
                    let start = events[..event.sequence as usize - 1]
                        .iter()
                        .rev()
                        .find(|e| {
                            e.turn_id == event.turn_id
                                && matches!(
                                    e.kind.as_str(),
                                    "compaction_started" | "compaction_finished"
                                )
                        })
                        .ok_or("No open operation owns checkpoint")?;
                    if start.kind != "compaction_started"
                        || start.data["operationId"].as_str() != Some(cp.operation_id.as_str())
                        || start.data["trigger"].as_str() != Some(cp.trigger.as_str())
                        || !matches!(cp.trigger.as_str(), "manual" | "automatic")
                    {
                        return Err("Checkpoint operation mismatch".into());
                    }
                    if cp.source_high_watermark >= event.sequence {
                        return Err("Invalid source watermark".into());
                    }
                    // Reconstruct exactly the projection seen at N. In particular a
                    // later terminal result can remove an earlier "outcome unknown" item.
                    if cp.schema_version == 1 {
                        cp.policy.validate_historical()?;
                    } else {
                        cp.policy.validate()?;
                    }
                    let active = (cp.trigger == "automatic").then_some(event.turn_id.as_str());
                    let mut replay_policy = cp.policy.clone();
                    if cp.thinking_mask_version.is_none() {
                        // Historical checkpoints predate latest-thinking protection.
                        replay_policy.mask_thinking_on_compact = false;
                    }
                    let prefix = super::items(
                        &events[..cp.source_high_watermark as usize],
                        active,
                        &replay_policy,
                    )?;
                    for node in &cp.new_nodes {
                        let start = items
                            .iter()
                            .position(|i| node.source_item_ids.first() == Some(&i.id))
                            .ok_or("Missing checkpoint source")?;
                        if !items
                            .get(start..start + node.source_item_ids.len())
                            .is_some_and(|s| s.iter().map(|i| &i.id).eq(&node.source_item_ids))
                        {
                            return Err("Changed checkpoint placement".into());
                        }
                    }
                    state.apply(&cp, &prefix, true)
                });
            if result.is_err() {
                state.view.warnings.push(format!(
                    "Checkpoint at event {} is unusable; using verified context",
                    event.sequence
                ));
            }
        }
        if let Some(last) = events
            .iter()
            .rev()
            .find(|e| e.kind == "compaction_finished")
        {
            state.view.last_operation_status = last.data["status"].as_str().map(str::to_owned);
            state.view.last_operation_usage =
                serde_json::from_value(last.data["usage"].clone()).unwrap_or_default();
        }
        state
    }
    // Replays candidate transformations against logical item order. A parent can replace
    // only the three roots currently at that position. Raw and summarized spans partition it.
    pub(super) fn apply(
        &mut self,
        cp: &Checkpoint,
        src: &[Item],
        check_pins: bool,
    ) -> Result<(), String> {
        if !matches!(cp.schema_version, 1 | 2)
            || cp.policy_version != 1
            || cp.thinking_mask_version.is_some_and(|v| v != 1)
            || cp.owner_agent_run_id.is_some()
            || cp.previous_checkpoint_id != self.view.checkpoint_id
            || cp.checkpoint_id.is_empty()
            || (cp.new_nodes.is_empty() && cp.masked_reasoning_ids.is_empty())
            || !cp
                .new_nodes
                .iter()
                .map(digest)
                .eq(cp.node_digests.iter().cloned())
            || cp.source_digest != source_digest(src)
            || cp.input_after >= cp.input_before
        {
            return Err("Invalid checkpoint predecessor, source or reduction".into());
        }
        let loc: HashMap<_, _> = src
            .iter()
            .enumerate()
            .map(|(idx, i)| (&i.id, idx))
            .collect();
        if cp.masked_reasoning_ids.iter().collect::<HashSet<_>>().len()
            != cp.masked_reasoning_ids.len()
        {
            return Err("Duplicate thinking mask coverage".into());
        }
        for id in &cp.masked_reasoning_ids {
            if !cp.policy.mask_thinking_on_compact
                || cp.thinking_mask_version != Some(1)
                || cp.schema_version != 2
                || !src.iter().any(|i| {
                    &i.id == id && i.kind == "model_reasoning" && i.mask_for_compact && !i.pinned
                })
            {
                return Err("Invalid thinking mask coverage".into());
            }
        }
        let mut next = self.clone();
        next.masked_reasoning_ids
            .extend(cp.masked_reasoning_ids.iter().cloned());
        let mut roots = next.view.roots.clone();
        for n in &cp.new_nodes {
            let start = *n
                .source_item_ids
                .first()
                .and_then(|id| loc.get(id))
                .ok_or("Unknown checkpoint source")?;
            let span = src
                .get(start..start + n.source_item_ids.len())
                .ok_or("Invalid checkpoint range")?;
            if !span.iter().map(|i| &i.id).eq(&n.source_item_ids)
                || (check_pins && span.iter().any(|i| i.pinned))
                || (cp.schema_version == 2 && span.iter().any(|i| i.owner != span[0].owner))
                || n.id.is_empty()
                || next.nodes.contains_key(&n.id)
            {
                return Err("Checkpoint coverage crosses a pin or is invalid".into());
            }
            let replaced: Vec<_> = roots
                .iter()
                .filter(|r| {
                    r.source_item_ids
                        .iter()
                        .any(|id| n.source_item_ids.contains(id))
                })
                .collect();
            if n.level == 0 {
                if !replaced.is_empty() || !n.children.is_empty() {
                    return Err("Overlapping leaf coverage".into());
                }
            } else if (cp.schema_version == 1 && replaced.len() != 3)
                || (cp.schema_version == 2 && replaced.is_empty())
                || !replaced.iter().map(|r| &r.id).eq(&n.children)
                || !replaced
                    .iter()
                    .flat_map(|r| r.source_item_ids.iter())
                    .eq(&n.source_item_ids)
                || replaced
                    .iter()
                    .any(|r| cp.schema_version == 1 && r.level.checked_add(1) != Some(n.level))
            {
                return Err("Invalid parent adjacency or child level".into());
            }
            let rebuilt = Node::new(span, &replaced, n.summary.clone())?;
            if rebuilt.source_ranges != n.source_ranges
                || rebuilt.source_digest != n.source_digest
                || rebuilt.child_digests != n.child_digests
                || rebuilt.required_fact_ids != n.required_fact_ids
            {
                return Err("Checkpoint digest or fact mismatch".into());
            }
            roots.retain(|r| !n.children.contains(&r.id));
            roots.push(n.clone());
            roots.sort_by_key(|r| loc.get(&r.source_item_ids[0]).copied());
            next.nodes.insert(n.id.clone(), n.clone());
        }
        if !roots.iter().map(|r| &r.id).eq(&cp.root_node_ids) {
            return Err("Checkpoint root set is invalid".into());
        }
        next.view.roots = roots;
        next.view.checkpoint_id = Some(cp.checkpoint_id.clone());
        next.view.input_before = Some(cp.input_before);
        next.view.input_after = Some(cp.input_after);
        next.view.target_reached = Some(cp.target_reached);
        next.view.compact_budget_reached = cp.compact_budget_reached;
        *self = next;
        Ok(())
    }
    pub fn render(
        &self,
        items: &[Item],
        exclude: Option<&str>,
    ) -> (Vec<ConversationMessage>, Vec<String>) {
        self.render_selected(items, exclude, &self.masked_reasoning_ids)
    }
    pub(super) fn render_selected(
        &self,
        items: &[Item],
        exclude: Option<&str>,
        hidden: &std::collections::HashSet<String>,
    ) -> (Vec<ConversationMessage>, Vec<String>) {
        let mut history: Vec<ConversationMessage> = vec![];
        let mut previous_raw = None;
        let mut omission_shown = false;
        let mut raw = vec![];
        let root_at: HashMap<_, _> = self
            .view
            .roots
            .iter()
            .filter_map(|n| n.source_item_ids.first().map(|id| (id, n)))
            .collect();
        let mut pos = 0;
        while pos < items.len() {
            let item = &items[pos];
            if let Some(n) = root_at.get(&item.id) {
                if Some(item.turn.as_str()) != exclude {
                    history.push(n.render(item));
                }
                previous_raw = None;
                pos += n.source_item_ids.len();
                continue;
            }
            if hidden.contains(&item.id) {
                if !omission_shown {
                    let mut marker = item.message.clone();
                    marker.content = include_str!("../../../config/context-cycle-mask.txt")
                        .trim()
                        .into();
                    history.push(marker);
                    omission_shown = true;
                }
                previous_raw = None;
                pos += 1;
                continue;
            }
            let outside_continuation = matches!(
                item.kind.as_str(),
                "child_run_started"
                    | "child_run_finished"
                    | "approval_requested"
                    | "tool_started"
                    | "model_reasoning"
            );
            if Some(item.turn.as_str()) != exclude || outside_continuation {
                if item.kind == "tool_result" && previous_raw == Some(item.sequence) {
                    if let Some(message) = history.last_mut() {
                        message.content.push('\n');
                        message.content.push_str(&item.message.content);
                    }
                } else {
                    history.push(item.message.clone());
                }
                previous_raw = Some(item.sequence);
                raw.push(item.id.clone());
            }
            pos += 1;
        }
        (history, raw)
    }
    pub(super) fn checkpoint(
        &self,
        src: &[Item],
        nodes: Vec<Node>,
        high: u64,
        operation: &str,
        trigger: &str,
        before: u64,
    ) -> Checkpoint {
        Checkpoint {
            schema_version: 1,
            policy_version: 1,
            checkpoint_id: uuid::Uuid::new_v4().to_string(),
            operation_id: operation.into(),
            previous_checkpoint_id: self.view.checkpoint_id.clone(),
            source_high_watermark: high,
            source_digest: source_digest(src),
            policy: Default::default(),
            owner_agent_run_id: None,
            node_digests: nodes.iter().map(digest).collect(),
            new_nodes: nodes,
            masked_reasoning_ids: vec![],
            thinking_mask_version: None,
            root_node_ids: vec![],
            trigger: trigger.into(),
            target_reached: false,
            input_before: before,
            input_after: 0,
            compact_budget_reached: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversations::ConversationId;
    use serde_json::json;
    fn source(seq: u64) -> Item {
        let time = chrono::Utc::now();
        let e = SessionEvent {
            session_id: ConversationId::new(),
            sequence: seq,
            turn_id: "t".into(),
            kind: "assistant".into(),
            timestamp: time,
            version: 1,
            truncated: false,
            data: json!({"content":"reported observation"}),
        };
        Item::new(
            &e,
            "/content",
            ConversationMessage {
                role: MessageRole::Assistant,
                created_at: time,
                content: "reported observation".into(),
            },
        )
    }
    #[test]
    fn thinking_masks_validate_source_kind_latest_cycle_policy_and_read_grants() {
        let mut old = source(1);
        old.kind = "model_reasoning".into();
        old.mask_for_compact = true;
        let mut latest = source(2);
        latest.kind = "model_reasoning".into();
        latest.pinned = true;
        let ordinary = source(3);
        let src = vec![old, latest, ordinary];
        let base = Frontier::default();
        let mut cp = base.checkpoint(&src, vec![], 3, "mask", "manual", 1000);
        cp.schema_version = 2;
        cp.input_after = 100;
        cp.masked_reasoning_ids = vec![src[0].id.clone()];
        cp.thinking_mask_version = Some(1);
        let mut valid = base.clone();
        valid.apply(&cp, &src, true).unwrap();
        let (_, grants) = valid.render(&src, None);
        assert!(!grants.contains(&src[0].id));
        assert!(grants.contains(&src[1].id));
        assert!(grants.contains(&src[2].id));
        for invalid in [
            vec![src[1].id.clone()],
            vec![src[2].id.clone()],
            vec![src[0].id.clone(), src[0].id.clone()],
            vec!["unknown".into()],
        ] {
            let mut bad = cp.clone();
            bad.masked_reasoning_ids = invalid;
            assert!(base.clone().apply(&bad, &src, true).is_err());
        }
        cp.policy.mask_thinking_on_compact = false;
        assert!(base.clone().apply(&cp, &src, true).is_err());
    }
    #[test]
    fn legacy_checkpoint_replays_original_pins_when_it_summarized_latest_thinking() {
        let event = |sequence, kind: &str, data| SessionEvent {
            version: 1,
            session_id: ConversationId::new(),
            turn_id: "t".into(),
            sequence,
            timestamp: chrono::Utc::now(),
            kind: kind.into(),
            data,
            truncated: false,
        };
        let first = event(
            1,
            "model_reasoning",
            json!({"callId":"old","content":"old reasoning"}),
        );
        let mut policy = super::super::EventCompactionPolicy {
            recent_exchanges: 0,
            recent_work_units: 0,
            mask_thinking_on_compact: false,
            ..Default::default()
        };
        let closed = event(2, "turn_finished", json!({"status":"succeeded"}));
        let prefix = vec![first.clone(), closed.clone()];
        let src = super::super::items(&prefix, None, &policy).unwrap();
        assert!(!src[0].pinned);
        let node = Node::new(
            &src,
            &[],
            StructuredSummary::from_records(
                super::super::RecordContext {
                    target: "goal".into(),
                    records: vec![],
                },
                &src,
            ),
        )
        .unwrap();
        let mut cp =
            Frontier::default().checkpoint(&src, vec![node.clone()], 2, "old", "manual", 1000);
        policy.mask_thinking_on_compact = true;
        cp.policy = policy;
        cp.schema_version = 2;
        cp.root_node_ids = vec![node.id.clone()];
        cp.input_after = 100;
        let events = vec![
            first,
            closed,
            event(
                3,
                "compaction_started",
                json!({"operationId":"old","trigger":"manual"}),
            ),
            event(
                4,
                "compaction_checkpoint",
                serde_json::to_value(cp).unwrap(),
            ),
        ];
        let current = crate::sessions::projection::source_items(&events).unwrap();
        let loaded = Frontier::load(&events, &current);
        assert!(
            loaded.view.warnings.is_empty(),
            "{:?}",
            loaded.view.warnings
        );
        assert_eq!(loaded.view.roots.len(), 1);
    }
    fn report(id: &str) -> StructuredSummary {
        serde_json::from_value(json!({"intent":[{"text":"historical claim","sources":[id],"evidence":"reported"}],"constraints":[],"decisions":[],"actions":[],"verification":[],"unresolved":[],"remaining":[],"references":[id],"requiredFactIds":[]})).unwrap()
    }
    #[test]
    fn merge_cannot_drop_inherited_references_even_when_all_native_facts_are_empty() {
        let items = (1..=3).map(source).collect::<Vec<_>>();
        let children: Vec<_> = items
            .iter()
            .map(|i| Node::new(std::slice::from_ref(i), &[], report(&i.id)).unwrap())
            .collect();
        assert!(Node::new(
            &items,
            &children.iter().collect::<Vec<_>>(),
            report(&items[0].id)
        )
        .is_err());
    }
    #[test]
    fn claims_require_real_source_ids_and_native_facts_for_observed_evidence() {
        let item = source(4);
        assert!(Node::new(std::slice::from_ref(&item), &[], report("forged-id")).is_err());
        let mut claimed = report(&item.id);
        claimed.intent[0].evidence = Evidence::Observed;
        assert!(Node::new(std::slice::from_ref(&item), &[], claimed).is_err());
        let mut empty = report(&item.id);
        empty.intent.clear();
        assert!(Node::new(&[item], &[], empty).is_err());
    }
    #[test]
    fn records_preserve_execution_failure_separately_from_successful_read() {
        let mut item = source(1);
        item.selection = Some(
            serde_json::json!({"executionId":"execution-42","revision":7,"executionStatus":"failed"}),
        );
        item.fact = Some("read_execution:succeeded".into());
        let context = super::super::RecordContext {
            target: "Inspect failure".into(),
            records: vec![],
        };
        let summary = StructuredSummary::from_records(context, std::slice::from_ref(&item));
        let visible = summary.visible();
        assert_eq!(visible["executionStatus"][0]["executionId"], "execution-42");
        assert_eq!(visible["executionStatus"][0]["executionStatus"], "failed");
        assert!(summary.validate(std::slice::from_ref(&item)).is_ok());
        let mut forged = summary;
        forged.native_evidence.clear();
        assert!(forged.validate(&[item]).is_err());
    }
    #[test]
    fn historical_policy_limits_remain_readable_after_new_settings_bounds() {
        let policy = super::super::EventCompactionPolicy {
            max_summary_jobs: 200,
            max_retries_per_job: 15,
            recent_exchanges: 2000,
            ..Default::default()
        };
        assert!(policy.validate().is_err());
        assert!(policy.validate_historical().is_ok());
    }
}
