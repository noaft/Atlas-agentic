use super::*;
use crate::conversations::{memory::fingerprint, MemoryCheckpoint};

pub struct ConversationLease {
    _file: File,
}
impl ConversationStore {
    pub fn acquire_execution(&self, id: &ConversationId) -> Result<ConversationLease, String> {
        let directory = self.root.join("leases");
        create_private_dir_all(&directory).map_err(|e| e.to_string())?;
        let file = private_file_options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(format!("{id}.lock")))
            .map_err(|e| e.to_string())?;
        file.try_lock_exclusive()
            .map_err(|_| "This conversation already has an active request".to_string())?;
        Ok(ConversationLease { _file: file })
    }
    pub fn load_memory(&self, _id: &ConversationId) -> Result<Option<MemoryCheckpoint>, String> {
        Ok(None)
    }
    pub fn replace_memory(
        &self,
        _id: &ConversationId,
        _expected: Option<&str>,
        _checkpoint: &MemoryCheckpoint,
    ) -> Result<(), String> {
        Err(
            "Conversation compaction is disabled. Start a new chat if the model context is full."
                .into(),
        )
    }
}
pub fn memory_fingerprint(messages: &[ConversationMessage]) -> Result<String, String> {
    fingerprint(messages)
}
