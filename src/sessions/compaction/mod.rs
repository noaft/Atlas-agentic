//! Source-addressed model context and validated derived checkpoints.
mod cache;
mod checkpoint;
mod drafts;
mod engine;
mod generation;
pub(crate) use drafts::DraftCache;
mod ledger;
pub(crate) mod masking;
mod record_ops;
mod records;
pub(crate) use checkpoint::Frontier;
pub use checkpoint::{CompactionView, Node, Range, StructuredSummary};
pub(crate) use engine::{operate, Operation, Selection, TurnCompactionState};
pub(crate) use ledger::{items, Item};
pub use records::{Record, RecordContext};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionDepth {
    #[default]
    Normal,
    Deep,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EventCompactionPolicy {
    pub auto_enabled: bool,
    #[serde(
        default = "default_mask_thinking_on_compact",
        alias = "mask_previous_cycles"
    )]
    pub mask_thinking_on_compact: bool,
    pub trigger_percent: u64,
    pub target_percent: u64,
    #[serde(default = "default_compact_budget_percent")]
    pub compact_budget_percent: u64,
    #[serde(default = "default_chunk_budget_percent")]
    pub chunk_budget_percent: u64,
    #[serde(default = "default_selection_rounds")]
    pub selection_rounds: usize,
    #[serde(default = "default_packing_factor")]
    pub packing_factor: u64,
    #[serde(default = "default_headroom_percent")]
    pub headroom_percent: u64,
    #[serde(default = "default_max_continuations")]
    pub max_continuations: usize,
    #[serde(default = "default_request_batch_size")]
    pub request_batch_size: usize,
    pub recent_exchanges: usize,
    pub recent_work_units: usize,
    pub leaf_output_tokens: u64,
    pub merge_output_tokens: u64,
    pub max_summary_jobs: usize,
    pub max_retries_per_job: usize,
    pub operation_deadline_seconds: u64,
    pub next_input_reserve_tokens: u64,
    pub safety_margin_tokens: u64,
}
impl Default for EventCompactionPolicy {
    fn default() -> Self {
        toml::from_str(include_str!("../../../config/event-compaction.toml"))
            .expect("bundled event compaction policy")
    }
}
impl EventCompactionPolicy {
    pub(crate) fn with_overrides(overrides: Option<toml::Table>) -> Result<Self, String> {
        let Some(mut overrides) = overrides else {
            return Ok(Self::default());
        };
        if let Some(old) = overrides.remove("mask_previous_cycles") {
            overrides.entry("mask_thinking_on_compact").or_insert(old);
        }
        let mut table: toml::Table =
            toml::from_str(include_str!("../../../config/event-compaction.toml"))
                .expect("bundled policy");
        table.extend(overrides);
        toml::Value::Table(table)
            .try_into()
            .map_err(|e| format!("Invalid event compaction policy: {e}"))
    }
    pub(super) fn validate_historical(&self) -> Result<(), String> {
        if self.target_percent == 0
            || self.target_percent >= self.trigger_percent
            || self.trigger_percent >= 100
            || self.leaf_output_tokens == 0
            || self.merge_output_tokens == 0
            || self.max_summary_jobs == 0
            || self.operation_deadline_seconds == 0
            || self.operation_deadline_seconds > 86400
        {
            return Err("Invalid historical compaction policy".into());
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=100).contains(&self.compact_budget_percent)
            || !(1..=100).contains(&self.chunk_budget_percent)
            || !(1..=2).contains(&self.selection_rounds)
            || !(1..=100).contains(&self.packing_factor)
            || !(1..100).contains(&self.headroom_percent)
            || !(1..=32).contains(&self.max_continuations)
            || !(1..=128).contains(&self.request_batch_size)
            || self.target_percent == 0
            || self.target_percent >= self.trigger_percent
            || self.trigger_percent >= 100
            || self.leaf_output_tokens == 0
            || self.merge_output_tokens == 0
            || !(1..=128).contains(&self.max_summary_jobs)
            || self.max_retries_per_job > 10
            || self.recent_exchanges > 1000
            || self.recent_work_units > 1000
            || self.operation_deadline_seconds == 0
            || self.operation_deadline_seconds > 86400
        {
            return Err("Invalid event compaction thresholds or operation budgets".into());
        }
        Ok(())
    }
}
pub(crate) fn digest<T: Serialize>(value: &T) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).expect("serializable context data"))
    )
}
pub(crate) fn bytes_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
mod live;

#[cfg(test)]
mod retry_tests;

#[cfg(test)]
mod records_tests;

fn default_compact_budget_percent() -> u64 {
    EventCompactionPolicy::default().compact_budget_percent
}

fn default_chunk_budget_percent() -> u64 {
    EventCompactionPolicy::default().chunk_budget_percent
}

fn default_selection_rounds() -> usize {
    EventCompactionPolicy::default().selection_rounds
}

fn default_packing_factor() -> u64 {
    EventCompactionPolicy::default().packing_factor
}

fn default_headroom_percent() -> u64 {
    EventCompactionPolicy::default().headroom_percent
}

fn default_max_continuations() -> usize {
    EventCompactionPolicy::default().max_continuations
}

fn default_request_batch_size() -> usize {
    EventCompactionPolicy::default().request_batch_size
}

fn default_mask_thinking_on_compact() -> bool {
    EventCompactionPolicy::default().mask_thinking_on_compact
}
