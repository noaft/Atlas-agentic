//! The root request owns this index. Only newly appended journal records are copied under
//! the writer mutex; projection, hashing, and every provider call happen outside the lock.
use super::{ledger::Ledger, EventCompactionPolicy, Frontier, Item};
use crate::sessions::{projection, SessionEvent, SessionJournal};

#[derive(Default)]
pub(super) struct SourceCache {
    pub events: Vec<SessionEvent>,
    pub items: Vec<Item>,
    pub frontier: Frontier,
    ledger: Ledger,
    cycles: super::masking::CycleIndex,
}
impl SourceCache {
    pub fn refresh(
        &mut self,
        journal: &SessionJournal,
        turn: Option<&str>,
        policy: &EventCompactionPolicy,
    ) -> Result<(), String> {
        let start = self.events.len();
        let delta = journal.with_events(|events| {
            Ok(events
                .get(start..)
                .ok_or("Session prefix changed")?
                .to_vec())
        })?;
        if delta.is_empty() {
            return Ok(());
        }
        let overlay = start == 0
            || delta.iter().any(|e| {
                matches!(
                    e.kind.as_str(),
                    "legacy_message" | "legacy_activity" | "saved_activity"
                )
            });
        let checkpoint = delta.iter().any(|e| e.kind == "compaction_checkpoint");
        for e in &delta {
            self.ledger.observe(e);
            self.cycles.observe(e);
            if overlay {
                continue;
            }
            let mut next = projection::source_items(std::slice::from_ref(e))?;
            if matches!(
                e.kind.as_str(),
                "tool_result" | "tool_denied" | "context_evidence"
            ) {
                if let Some(item) = next.first() {
                    self.items.retain(|i| {
                        i.work != item.work
                            || !((i.kind == "tool_started" && e.kind != "context_evidence")
                                || (i.kind == "tool_result"
                                    && i.part == "/details"
                                    && e.kind == "context_evidence"))
                    });
                    if e.kind == "tool_result"
                        && self
                            .items
                            .iter()
                            .any(|i| i.work == item.work && i.kind == "context_evidence")
                    {
                        next.retain(|i| i.part != "/details");
                    }
                }
            }
            self.cycles.stamp(&mut next);
            self.items.extend(next);
        }
        self.events.extend(delta);
        if overlay {
            self.items = projection::source_items(&self.events)?;
        }
        self.ledger
            .mark_context_pins(&self.events, turn, policy, &mut self.items);
        if overlay || checkpoint {
            self.frontier = Frontier::load(&self.events, &self.items);
        }
        Ok(())
    }
}
