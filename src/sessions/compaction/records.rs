//! Small derived records. Model drafts never control record identities or storage.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub id: String,
    pub action: String,
    pub change: String,
}
impl Record {
    pub(super) fn new(action: String, change: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            action,
            change,
        }
    }
    pub(super) fn valid(&self) -> bool {
        !self.id.is_empty() && !self.action.trim().is_empty() && !self.change.trim().is_empty()
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordContext {
    pub target: String,
    pub records: Vec<Record>,
}
impl RecordContext {
    pub(super) fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        !self.target.trim().is_empty()
            && self.records.iter().all(|r| r.valid() && ids.insert(&r.id))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordDraft {
    action: String,
    change: String,
}
impl RecordDraft {
    fn valid(&self) -> bool {
        !self.action.trim().is_empty() && !self.change.trim().is_empty()
    }
    pub(super) fn into_record(self) -> Record {
        Record::new(self.action, self.change)
    }
}
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum GenerationSignal {
    Continue,
    #[default]
    Done,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordPage {
    target: String,
    records: Vec<RecordDraft>,
    #[serde(default)]
    signal: GenerationSignal,
}
impl RecordPage {
    pub(super) fn reconciled_target(self) -> Result<String, String> {
        if self.target.trim().is_empty()
            || !matches!(self.signal, GenerationSignal::Done)
            || self.records.iter().any(|r| !r.valid())
        {
            return Err("Invalid reconciled Target".into());
        }
        Ok(self.target)
    }
    pub fn append(
        self,
        target: &mut String,
        accepted: &mut Vec<RecordDraft>,
    ) -> Result<bool, String> {
        if self.target.trim().is_empty() || self.records.iter().any(|r| !r.valid()) {
            return Err("Invalid compact target or record".into());
        }
        let mut seen: HashSet<_> = accepted
            .iter()
            .map(|r| (r.action.trim().to_owned(), r.change.trim().to_owned()))
            .collect();
        let new = self
            .records
            .into_iter()
            .filter(|r| seen.insert((r.action.trim().to_owned(), r.change.trim().to_owned())))
            .collect::<Vec<_>>();
        let done = matches!(self.signal, GenerationSignal::Done);
        if !done && new.is_empty() {
            return Err("Compact continuation made no progress".into());
        }
        *target = self.target;
        accepted.extend(new);
        Ok(done)
    }
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Join {
    ids: Vec<String>,
    records: Vec<RecordDraft>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordSelection {
    #[serde(default)]
    scores: Option<std::collections::HashMap<String, u8>>,
    keep: Vec<String>,
    drop: Vec<String>,
    join: Vec<Join>,
}
impl RecordSelection {
    pub fn validate_scores(&self, old: &[Record], locked: &HashSet<String>) -> Result<(), String> {
        let scores = self
            .scores
            .as_ref()
            .ok_or("Ranking round requires relevance scores")?;
        if scores.len() != old.len()
            || old
                .iter()
                .any(|r| !scores.get(&r.id).is_some_and(|s| *s <= 100))
        {
            return Err("Invalid record relevance scores".into());
        }
        let lowest_kept = self
            .keep
            .iter()
            .filter(|id| !locked.contains(*id))
            .filter_map(|id| scores.get(id))
            .min();
        if lowest_kept.is_some_and(|lowest| {
            self.drop
                .iter()
                .chain(self.join.iter().flat_map(|g| g.ids.iter()))
                .any(|id| scores.get(id).is_some_and(|score| score > lowest))
        }) {
            return Err(
                "Ranking must compact lower relevance records before higher relevance records"
                    .into(),
            );
        }
        Ok(())
    }
    pub fn apply(&self, old: &[Record], protected: bool) -> Result<Vec<Record>, String> {
        let known: HashSet<_> = old.iter().map(|r| r.id.as_str()).collect();
        let mut seen = HashSet::new();
        for id in self
            .keep
            .iter()
            .chain(&self.drop)
            .chain(self.join.iter().flat_map(|g| &g.ids))
        {
            if !known.contains(id.as_str()) || !seen.insert(id.as_str()) {
                return Err("Record selector contains duplicate or unknown IDs".into());
            }
        }
        if seen != known
            || (protected && !self.drop.is_empty())
            || self.join.iter().any(|g| {
                g.ids.is_empty() || g.records.is_empty() || g.records.iter().any(|r| !r.valid())
            })
        {
            return Err("Record selector omitted IDs or protected information".into());
        }
        // Emit replacements at the first original position; model order cannot reorder history.
        let mut emitted = HashSet::new();
        let mut next = vec![];
        for record in old {
            if self.keep.contains(&record.id) {
                next.push(record.clone());
            }
            if let Some((idx, group)) = self
                .join
                .iter()
                .enumerate()
                .find(|(_, g)| g.ids.contains(&record.id))
            {
                if emitted.insert(idx) {
                    next.extend(group.records.iter().cloned().map(RecordDraft::into_record));
                }
            }
        }
        Ok(next)
    }
}
