//! Source-addressed model context and validated derived checkpoints.
mod cache;
mod checkpoint;
mod engine;
mod ledger;
pub(crate) use checkpoint::Frontier;
pub use checkpoint::{CompactionView, Node, Range, StructuredSummary};
pub(crate) use engine::{operate, Operation, Selection, TurnCompactionState};
pub(crate) use ledger::{items, Item};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionDepth {
    #[default]
    Normal,
    Deep,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EventCompactionPolicy {
    pub auto_enabled: bool,
    pub trigger_percent: u64,
    pub target_percent: u64,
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
        let Some(overrides) = overrides else {
            return Ok(Self::default());
        };
        let mut table: toml::Table =
            toml::from_str(include_str!("../../../config/event-compaction.toml"))
                .expect("bundled policy");
        table.extend(overrides);
        toml::Value::Table(table)
            .try_into()
            .map_err(|e| format!("Invalid event compaction policy: {e}"))
    }
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.target_percent == 0
            || self.target_percent >= self.trigger_percent
            || self.trigger_percent >= 100
            || self.leaf_output_tokens == 0
            || self.merge_output_tokens == 0
            || self.max_summary_jobs == 0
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
