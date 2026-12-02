//! Private, passive RAM state. No locks are held while a provider is running.
use super::generation::GenerationDraft;
use crate::conversations::ConversationId;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub(crate) struct DraftCache(Arc<Mutex<HashMap<ConversationId, Entry>>>);
struct Entry {
    token: Arc<()>,
    active: bool,
    draft: Option<GenerationDraft>,
}
pub(crate) struct DraftLease(Arc<()>);
impl DraftCache {
    pub fn take(
        &self,
        id: &ConversationId,
    ) -> Result<(DraftLease, Option<GenerationDraft>), String> {
        let mut entries = self
            .0
            .lock()
            .map_err(|_| "Compaction draft state unavailable")?;
        let entry = entries.entry(id.clone()).or_insert_with(|| Entry {
            token: Arc::new(()),
            active: false,
            draft: None,
        });
        if entry.active {
            return Err("Compaction already owns this conversation's generation draft".into());
        }
        entry.active = true;
        Ok((DraftLease(entry.token.clone()), entry.draft.take()))
    }
    pub fn finish(
        &self,
        id: &ConversationId,
        lease: DraftLease,
        draft: Option<GenerationDraft>,
    ) -> Result<(), String> {
        let mut entries = self
            .0
            .lock()
            .map_err(|_| "Compaction draft state unavailable")?;
        if let Some(entry) = entries
            .get_mut(id)
            .filter(|e| Arc::ptr_eq(&e.token, &lease.0))
        {
            // An explicit eviction/Stop removes the entry. An older worker must
            // never resurrect it or overwrite a newer owner's draft.
            if draft.is_none() {
                entries.remove(id);
            } else {
                entry.active = false;
                entry.draft = draft;
            }
        }
        Ok(())
    }
    pub fn clear(&self, id: &ConversationId) -> Result<(), String> {
        self.0
            .lock()
            .map_err(|_| "Compaction draft state unavailable")?
            .remove(id);
        Ok(())
    }
}
