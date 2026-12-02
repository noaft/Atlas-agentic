use super::{io, writer, SessionDocument, SessionJournal, SessionMetadata};
use crate::{conversations::ConversationId, observability::SessionConfig};
use chrono::{DateTime, FixedOffset};
use fs2::FileExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) type Publish = dyn Fn(&Path, &Path) -> std::io::Result<()> + Send + Sync;

#[derive(Clone)]
pub struct SessionStore {
    pub(super) root: PathBuf,
    pub(super) config: SessionConfig,
    pub(super) publisher: Arc<Publish>,
    pub(super) compaction_drafts: super::compaction::DraftCache,
}
impl SessionStore {
    pub fn new(root: &Path, config: SessionConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            root: root.to_owned(),
            config,
            publisher: Arc::new(|from, to| fs::rename(from, to)),
            compaction_drafts: Default::default(),
        })
    }

    pub(crate) fn with_compaction_drafts(mut self, drafts: super::compaction::DraftCache) -> Self {
        self.compaction_drafts = drafts;
        self
    }

    pub(crate) fn with_publisher(mut self, publisher: Arc<Publish>) -> Self {
        self.publisher = publisher;
        self
    }

    fn directory(&self) -> PathBuf {
        self.root.join(&self.config.directory)
    }

    pub fn open(
        &self,
        id: Option<&ConversationId>,
        draft: Option<&str>,
        first: DateTime<FixedOffset>,
    ) -> Result<SessionJournal, String> {
        let journal = self.stage(id, draft, first)?;
        journal.activate()?;
        Ok(journal)
    }

    pub fn stage(
        &self,
        id: Option<&ConversationId>,
        draft: Option<&str>,
        first: DateTime<FixedOffset>,
    ) -> Result<SessionJournal, String> {
        let root = io::directory(&self.root, Path::new(&self.config.directory))?;
        // A saved UUID already identifies the owner. Continuing it under a
        // new process scope must preserve its original draft binding.
        let draft = if id.is_some() { None } else { draft };
        let hash = draft.map(|key| format!("{:x}", Sha256::digest(key.as_bytes())));
        let draft_lease = hash
            .as_ref()
            .map(|key| lease(&root, &format!("draft-{key}")))
            .transpose()?;
        let id = match (id, &hash) {
            (Some(id), _) => id.clone(),
            (None, Some(hash)) => self.draft_id(hash)?,
            (None, None) => ConversationId::new(),
        };
        let session_lease = lease(&root, &id.to_string())?;
        if self.archived_path(&id).exists() {
            return Err("Session has been archived".into());
        }
        let existing = self.find(&id)?;
        let (path, document) = if let Some(path) = existing {
            let document = self.read_path(&path, &id)?;
            (path.with_extension("json"), Some(document))
        } else {
            (root.join(relative_path(first, &id)), None)
        };
        SessionJournal::stage(
            self.clone(),
            path,
            id,
            first,
            hash,
            document,
            (session_lease, draft_lease),
        )
    }

    fn draft_id(&self, hash: &str) -> Result<ConversationId, String> {
        // A native draft can locate its own file even when the document is
        // damaged. Avoid parsing every transcript on the normal resume path.
        let bytes = Sha256::digest(hash.as_bytes());
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&bytes[..16]);
        let preferred = ConversationId::parse(
            &uuid::Builder::from_custom_bytes(uuid)
                .into_uuid()
                .to_string(),
        )?;
        let paths = self.paths()?;
        if paths.iter().any(|(id, _)| id == &preferred) {
            return Ok(preferred);
        }
        let index = self.directory().join("index.json");
        if index.exists() {
            #[derive(Deserialize)]
            struct LegacyIndex {
                version: u32,
                drafts: BTreeMap<String, ConversationId>,
            }
            let index: LegacyIndex = io::read(&index, self.config.max_index_bytes)?;
            if index.version != 1 {
                return Err("Unsupported session index version".into());
            }
            if let Some(id) = index
                .drafts
                .get(hash)
                .filter(|id| paths.iter().any(|(key, _)| key == *id))
            {
                return Ok(id.clone());
            }
        }
        // Explicitly migrated or older randomly named drafts are located by
        // their own metadata. A damaged unrelated file cannot claim this key.
        #[derive(Deserialize)]
        struct Header {
            metadata: SessionMetadata,
        }
        for (id, path) in paths {
            if path.extension().is_none() {
                continue;
            }
            match io::read::<Header>(&path, self.config.max_session_bytes) {
                Ok(doc) if doc.metadata.draft_hash.as_deref() == Some(hash) => return Ok(id),
                Ok(_) => {}
                Err(_) => crate::diagnostics::event(
                    "WARN",
                    "session.unreadable_metadata",
                    serde_json::json!({"sessionId":id}),
                ),
            }
        }
        Ok(if self.archived_path(&preferred).exists() {
            ConversationId::new()
        } else {
            preferred
        })
    }
    pub fn compaction_view(
        &self,
        id: &ConversationId,
    ) -> Result<super::compaction::CompactionView, String> {
        let path = self.find(id)?.ok_or("Saved session not found")?;
        let doc = self.read_path(&path, id)?;
        let items = super::compaction::items(
            &doc.events,
            doc.metadata.active_turn.as_deref(),
            &Default::default(),
        )?;
        Ok(super::compaction::Frontier::load(&doc.events, &items).view)
    }
    pub fn find(&self, id: &ConversationId) -> Result<Option<PathBuf>, String> {
        Ok(self
            .paths()?
            .into_iter()
            .find(|(key, _)| key == id)
            .map(|(_, path)| path))
    }

    pub(crate) fn conversation(
        &self,
        id: &ConversationId,
    ) -> Result<Option<crate::conversations::Conversation>, String> {
        let Some(path) = self.find(id)? else {
            return Ok(None);
        };
        self.project_published(id, &path)
    }

    fn project_published(
        &self,
        id: &ConversationId,
        path: &Path,
    ) -> Result<Option<crate::conversations::Conversation>, String> {
        let mut document = self.read_path(path, id)?;
        if document.metadata.conversation.is_none() {
            return Ok(None);
        }
        if document.metadata.active_turn.is_some() && self.writer_absent(id)? {
            // The previous writer might have finished between the snapshot and
            // lease check. Refresh before projecting an interruption.
            let fresh = self.read_path(path, id)?;
            let same_turn = fresh.metadata.active_turn == document.metadata.active_turn
                && fresh.metadata.last_sequence == document.metadata.last_sequence;
            document = fresh;
            if same_turn {
                let last = document
                    .events
                    .last()
                    .ok_or("Missing active session turn")?;
                document.events.push(super::SessionEvent {
                    version: 1,
                    session_id: id.clone(),
                    turn_id: last.turn_id.clone(),
                    sequence: last.sequence.saturating_add(1),
                    timestamp: last.timestamp,
                    kind: "turn_recovered".into(),
                    data: serde_json::json!({"status":"interrupted"}),
                    truncated: false,
                });
            }
        }
        super::projection::conversation(&document.metadata, &document.events).map(Some)
    }

    fn writer_absent(&self, id: &ConversationId) -> Result<bool, String> {
        let path = self.directory().join(".locks").join(format!("{id}.lock"));
        match io::options().read(true).open(path) {
            Ok(lock) => match FileExt::try_lock_shared(&lock) {
                Ok(()) => Ok(true),
                Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                    Ok(false)
                }
                Err(_) => Err("Could not check session writer lease".into()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(_) => Err("Could not inspect session writer lease".into()),
        }
    }

    pub(crate) fn configured_at(
        &self,
        time: chrono::DateTime<chrono::Utc>,
    ) -> DateTime<FixedOffset> {
        self.config.at(time)
    }

    pub(crate) fn conversation_list(
        &self,
    ) -> Result<Vec<crate::conversations::ConversationMetadata>, String> {
        let mut list = Vec::new();
        for (id, path) in self.paths()? {
            if let Some(conversation) = self.project_published(&id, &path)? {
                list.push(conversation.metadata);
            }
        }
        Ok(list)
    }

    /// Inspect only canonical date components and UUID filenames. Dated files
    /// stay discoverable after upgrades, crashes, or loss of the legacy index.
    fn paths(&self) -> Result<Vec<(ConversationId, PathBuf)>, String> {
        let root = self.directory();
        if !root
            .try_exists()
            .map_err(|_| "Could not inspect session directory")?
        {
            return Ok(Vec::new());
        }
        io::directory(&self.root, Path::new(&self.config.directory))?;
        let mut parents = vec![root];
        for width in [4, 2, 2] {
            let mut children = Vec::new();
            for parent in parents {
                for entry in entries(&parent)? {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.len() == width && name.bytes().all(|b| b.is_ascii_digit()) {
                        if !entry
                            .file_type()
                            .map_err(|_| "Could not inspect session directory")?
                            .is_dir()
                        {
                            return Err("Unsafe dated session directory".into());
                        }
                        children.push(entry.path());
                    }
                }
            }
            parents = children;
        }
        let mut files = BTreeMap::<String, PathBuf>::new();
        for day in parents {
            for entry in entries(&day)? {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let stem = name.strip_suffix(".json").unwrap_or(&name);
                let Some((time, id)) = stem.split_once('_') else {
                    continue;
                };
                if time.len() != 12 || !time.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(key) = ConversationId::parse(id) else {
                    continue;
                };
                if key.to_string() != id || self.archived_path(&key).exists() {
                    continue;
                }
                let path = entry.path();
                let ty = entry
                    .file_type()
                    .map_err(|_| "Could not inspect session file")?;
                let json = name.ends_with(".json");
                if (json && !ty.is_file()) || (!json && !ty.is_dir()) {
                    return Err("Unsafe dated session file".into());
                }
                if let Some(other) = files.get(id) {
                    if other.with_extension("json") != path.with_extension("json") {
                        return Err("Duplicate dated session identity".into());
                    }
                    if !json {
                        continue;
                    }
                }
                files.insert(id.to_owned(), path);
            }
        }
        files
            .into_iter()
            .map(|(id, path)| Ok((ConversationId::parse(&id)?, path)))
            .collect()
    }

    pub(super) fn read_path(
        &self,
        path: &Path,
        id: &ConversationId,
    ) -> Result<SessionDocument, String> {
        let file = path.with_extension("json");
        let legacy = file.with_extension("");
        let mut document: SessionDocument = if path.is_file() {
            io::read(path, self.config.max_session_bytes)?
        } else {
            let _lease = super::legacy::lease(&self.directory(), &legacy)?
                .ok_or("Missing legacy session lease")?;
            let meta: SessionMetadata =
                io::read(&legacy.join("session.json"), self.config.max_event_bytes)?;
            super::legacy::read(&legacy, &self.config, id, meta.first_sent_at)?
        };
        let first = document.metadata.first_sent_at;
        if self.directory().join(relative_path(first, id)) != file {
            return Err("Session filename does not match its metadata".into());
        }
        document.metadata = writer::validate(&document, &self.config, id, first)?;
        Ok(document)
    }

    pub(super) fn archived_path(&self, id: &ConversationId) -> PathBuf {
        self.root.join("trash").join(format!("{id}.session"))
    }

    pub fn archive(&self, id: &ConversationId) -> Result<Option<ArchivedSession>, String> {
        let root = io::directory(&self.root, Path::new(&self.config.directory))?;
        let lease = lease(&root, &id.to_string())?;
        let Some(original) = self.find(id)? else {
            return Ok(None);
        };
        let legacy = original.with_extension("");
        let _legacy_lease = super::legacy::lease(&root, &legacy)?;
        let trash = io::directory(&self.root, Path::new("trash"))?;
        let archived = self.archived_path(id);
        let mut moves = super::legacy::archive_paths(&self.root, &trash, id)?;
        if original != legacy && legacy.exists() {
            moves.push((legacy, trash.join(format!("{id}.legacy-session"))));
        }
        // Move the authoritative session last. If the process exits earlier,
        // the complete imported session still supplies all conversation data.
        moves.push((original, archived.clone()));
        move_all(&moves)?;
        Ok(Some(ArchivedSession {
            moves,
            archived,
            _lease: lease,
        }))
    }
}

pub struct ArchivedSession {
    moves: Vec<(PathBuf, PathBuf)>,
    archived: PathBuf,
    _lease: File,
}
impl ArchivedSession {
    pub fn path(&self) -> &Path {
        &self.archived
    }
    pub fn restore(self) -> Result<(), String> {
        let reverse = self
            .moves
            .into_iter()
            .rev()
            .map(|(a, b)| (b, a))
            .collect::<Vec<_>>();
        move_all(&reverse)
    }
}

fn move_all(moves: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    for (_, to) in moves {
        match fs::symlink_metadata(to) {
            Ok(_) => return Err("Session archive cannot replace existing files".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Could not inspect session archive destination".into()),
        }
    }
    for (position, (from, to)) in moves.iter().enumerate() {
        if let Err(error) = fs::rename(from, to) {
            let mut rollback_failed = false;
            for (from, to) in moves[..position].iter().rev() {
                rollback_failed |= fs::rename(to, from).is_err();
            }
            return Err(if rollback_failed {
                format!("Session archive failed, with an incomplete rollback: {error}")
            } else {
                format!("Could not move session archive: {error}")
            });
        }
    }
    Ok(())
}

fn entries(path: &Path) -> Result<Vec<fs::DirEntry>, String> {
    fs::read_dir(path)
        .and_then(|entries| entries.collect())
        .map_err(|_| "Could not list dated sessions".into())
}
fn relative_path(first: DateTime<FixedOffset>, id: &ConversationId) -> PathBuf {
    PathBuf::from(first.format("%Y/%m/%d").to_string())
        .join(format!("{}_{id}.json", first.format("%H%M%S%6f")))
}
fn lease(root: &Path, key: &str) -> Result<File, String> {
    let locks = io::directory(root, Path::new(".locks"))?;
    let lease = io::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(locks.join(format!("{key}.lock")))
        .map_err(|_| "Could not open session lease")?;
    lease
        .try_lock_exclusive()
        .map_err(|_| "Session is already running")?;
    Ok(lease)
}
