mod import;
pub mod memory;
use std::{
    collections::BTreeMap,
    env, fmt,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::sessions::{SessionJournal, SessionStore};
use chrono::Utc;
use directories::BaseDirs;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{permissions::PermissionMode, turns::TurnInput};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use super::{
    ActivityTurn, Conversation, ConversationId, ConversationMessage, ConversationMetadata,
    ACTIVITY_VERSION,
};

const INDEX_VERSION: u32 = 1;
const FALLBACK_TITLE: &str = "Untitled conversation";
type SessionPublisher = dyn Fn(&Path, &Path) -> io::Result<()> + Send + Sync;

#[derive(Debug, Serialize, Deserialize)]
struct ConversationIndex {
    version: u32,
    conversations: Vec<ConversationMetadata>,
}

impl Default for ConversationIndex {
    fn default() -> Self {
        Self {
            version: INDEX_VERSION,
            conversations: Vec::new(),
        }
    }
}

#[derive(Clone)]
pub struct ConversationStore {
    root: PathBuf,
    publisher: Arc<SessionPublisher>,
    compaction_drafts: crate::sessions::compaction::DraftCache,
}

impl fmt::Debug for ConversationStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConversationStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl ConversationStore {
    /// Discard only passive, incomplete compaction state; raw history is unchanged.
    pub fn discard_compaction_draft(&self, id: &ConversationId) -> Result<(), String> {
        self.compaction_drafts.clear(id)
    }

    /// Native data root shared by conversation history and private execution artifacts.
    pub fn data_root(&self) -> &Path {
        &self.root
    }

    pub fn from_user_data() -> Result<Self, String> {
        if let Some(root) = env::var_os("ATLAS_DATA_DIR") {
            return Ok(Self::at(PathBuf::from(root)));
        }

        let root = BaseDirs::new()
            .ok_or_else(|| "could not resolve the user-local data directory".to_string())?
            .data_local_dir()
            .join("atlas");
        Ok(Self::at(root))
    }

    pub fn at(root: PathBuf) -> Self {
        Self::at_with_index_publisher(root, |source, destination| fs::rename(source, destination))
    }

    /// Compatibility constructor for injecting atomic session publication in tests.
    #[doc(hidden)]
    pub fn at_with_index_publisher(
        root: PathBuf,
        index_publisher: impl Fn(&Path, &Path) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            root,
            publisher: Arc::new(index_publisher),
            compaction_drafts: Default::default(),
        }
    }

    pub fn create_turn(&self, user: &str, assistant: &str) -> Result<ConversationMetadata, String> {
        self.create_turn_with_workspace(user, assistant, None)
    }

    pub fn create_turn_with_workspace(
        &self,
        user: &str,
        assistant: &str,
        workspace: Option<&Path>,
    ) -> Result<ConversationMetadata, String> {
        self.create_turn_with_workspace_and_permission(user, assistant, workspace, None)
    }

    pub fn create_turn_with_workspace_and_permission(
        &self,
        user: &str,
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
    ) -> Result<ConversationMetadata, String> {
        self.create_turn_inner(user, &[], assistant, workspace, permission_mode, None)
    }

    pub fn create_turn_with_activity(
        &self,
        user: &str,
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
        activity: ActivityTurn,
    ) -> Result<ConversationMetadata, String> {
        self.create_turn_with_inputs_and_activity(
            user,
            &[],
            assistant,
            workspace,
            permission_mode,
            activity,
        )
    }

    pub fn create_turn_with_inputs_and_activity(
        &self,
        user: &str,
        additional_inputs: &[TurnInput],
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
        activity: ActivityTurn,
    ) -> Result<ConversationMetadata, String> {
        self.create_turn_inner(
            user,
            additional_inputs,
            assistant,
            workspace,
            permission_mode,
            Some(activity),
        )
    }

    pub fn compaction_view(
        &self,
        id: &ConversationId,
    ) -> Result<crate::sessions::compaction::CompactionView, String> {
        self.sessions()?.compaction_view(id)
    }
    fn sessions(&self) -> Result<SessionStore, String> {
        SessionStore::new(
            &self.root,
            crate::observability::ObservabilityConfig::load()?.session,
        )
    }

    pub fn stage_session(
        &self,
        sessions: &SessionStore,
        id: Option<&ConversationId>,
        draft: Option<&str>,
        first: chrono::DateTime<chrono::FixedOffset>,
    ) -> Result<SessionJournal, String> {
        let sessions = sessions
            .clone()
            .with_publisher(self.publisher.clone())
            .with_compaction_drafts(self.compaction_drafts.clone());
        let journal = sessions.stage(id, draft, first)?;
        if journal.metadata()?.conversation.is_none() {
            if let Some(saved) = self.load_legacy(&journal.id())? {
                import::history(&journal, saved)?;
            } else {
                let native = journal.metadata()?;
                let created_at = native.first_sent_at.with_timezone(&Utc);
                let (workspace_path, permission_mode) = import::legacy_authority(&journal)?;
                journal.set_conversation_metadata(ConversationMetadata {
                    id: native.id,
                    title: FALLBACK_TITLE.into(),
                    title_attempted: false,
                    created_at,
                    updated_at: created_at,
                    message_count: 0,
                    workspace_path,
                    permission_mode,
                })?;
            }
        }
        Ok(journal)
    }

    fn create_turn_inner(
        &self,
        user: &str,
        additional_inputs: &[TurnInput],
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
        activity: Option<ActivityTurn>,
    ) -> Result<ConversationMetadata, String> {
        let workspace_path = workspace.map(validate_workspace).transpose()?;
        self.with_exclusive_lock(|| {
            let sessions = self.sessions()?;
            let now = Utc::now();
            let journal = self.stage_session(&sessions, None, None, sessions.configured_at(now))?;
            journal.set_conversation_metadata(ConversationMetadata {
                id: journal.id(),
                title: FALLBACK_TITLE.into(),
                title_attempted: false,
                created_at: now,
                updated_at: now,
                message_count: 0,
                workspace_path,
                permission_mode,
            })?;
            save_turn(&journal, user, additional_inputs, assistant, activity)
        })
    }

    pub fn assign_workspace(
        &self,
        id: &ConversationId,
        workspace: &Path,
    ) -> Result<ConversationMetadata, String> {
        let workspace = validate_workspace(workspace)?;
        self.update_metadata(id, |m| {
            m.workspace_path = Some(workspace);
            m.updated_at = Utc::now();
        })
    }

    pub fn set_permission_mode(
        &self,
        id: &ConversationId,
        permission_mode: PermissionMode,
    ) -> Result<ConversationMetadata, String> {
        self.update_metadata(id, |metadata| {
            metadata.permission_mode = Some(permission_mode);
        })
    }

    pub fn append_turn(
        &self,
        id: &ConversationId,
        user: &str,
        assistant: &str,
    ) -> Result<ConversationMetadata, String> {
        self.append_turn_with_workspace_if_missing(id, user, assistant, None)
    }

    pub fn append_turn_with_workspace_if_missing(
        &self,
        id: &ConversationId,
        user: &str,
        assistant: &str,
        workspace: Option<&Path>,
    ) -> Result<ConversationMetadata, String> {
        self.append_turn_with_workspace_and_permission_if_missing(
            id, user, assistant, workspace, None,
        )
    }

    pub fn append_turn_with_workspace_and_permission_if_missing(
        &self,
        id: &ConversationId,
        user: &str,
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
    ) -> Result<ConversationMetadata, String> {
        self.append_turn_inner(id, user, &[], assistant, workspace, permission_mode, None)
    }

    pub fn append_turn_with_activity(
        &self,
        id: &ConversationId,
        user: &str,
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
        activity: ActivityTurn,
    ) -> Result<ConversationMetadata, String> {
        self.append_turn_with_inputs_and_activity(
            id,
            user,
            &[],
            assistant,
            workspace,
            permission_mode,
            activity,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_turn_with_inputs_and_activity(
        &self,
        id: &ConversationId,
        user: &str,
        additional_inputs: &[TurnInput],
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
        activity: ActivityTurn,
    ) -> Result<ConversationMetadata, String> {
        self.append_turn_inner(
            id,
            user,
            additional_inputs,
            assistant,
            workspace,
            permission_mode,
            Some(activity),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_turn_inner(
        &self,
        id: &ConversationId,
        user: &str,
        additional_inputs: &[TurnInput],
        assistant: &str,
        workspace: Option<&Path>,
        permission_mode: Option<PermissionMode>,
        activity: Option<ActivityTurn>,
    ) -> Result<ConversationMetadata, String> {
        self.with_exclusive_lock(|| {
            let journal = self.stage_existing(id)?;
            let mut metadata = journal.conversation()?.metadata;
            if metadata.workspace_path.is_none() {
                metadata.workspace_path = workspace.map(validate_workspace).transpose()?;
            }
            if metadata.permission_mode.is_none() {
                metadata.permission_mode = permission_mode;
            }
            journal.set_conversation_metadata(metadata)?;
            save_turn(&journal, user, additional_inputs, assistant, activity)
        })
    }

    fn load_legacy(&self, id: &ConversationId) -> Result<Option<Conversation>, String> {
        if !self
            .history_path(id)
            .try_exists()
            .map_err(|e| format!("Could not inspect legacy conversation history: {e}"))?
        {
            return Ok(None);
        }
        if self
            .root
            .join("trash")
            .join(format!("{id}.session"))
            .exists()
        {
            return Ok(None);
        }
        let Some(mut metadata) = self
            .read_index()?
            .conversations
            .into_iter()
            .find(|m| &m.id == id)
        else {
            return Ok(None);
        };
        let messages = self.read_history(&self.history_path(id))?;
        let activities = self.read_activities(&self.activity_path(id), messages.len())?;
        reconcile_metadata(&mut metadata, &messages);
        Ok(Some(Conversation {
            metadata,
            messages,
            activities,
            memory: None,
        }))
    }

    fn stage_existing(&self, id: &ConversationId) -> Result<SessionJournal, String> {
        let sessions = self.sessions()?;
        if self
            .root
            .join("trash")
            .join(format!("{id}.session"))
            .exists()
        {
            return Err(format!("conversation not found: {id}"));
        }
        let first = if let Some(c) = sessions.conversation(id)? {
            c.metadata.created_at
        } else {
            self.load_legacy(id)?
                .ok_or_else(|| format!("conversation not found: {id}"))?
                .metadata
                .created_at
        };
        self.stage_session(&sessions, Some(id), None, sessions.configured_at(first))
    }

    pub fn load(&self, id: &ConversationId) -> Result<Conversation, String> {
        self.with_shared_lock(|| {
            if let Some(c) = self.sessions()?.conversation(id)? {
                return Ok(c);
            }
            self.load_legacy(id)?
                .ok_or_else(|| format!("conversation not found: {id}"))
        })
    }

    pub fn list(&self) -> Result<Vec<ConversationMetadata>, String> {
        self.with_shared_lock(|| {
            let sessions = self.sessions()?;
            let mut items = BTreeMap::new();
            for metadata in self.read_index()?.conversations {
                if self
                    .history_path(&metadata.id)
                    .try_exists()
                    .map_err(|e| format!("Could not inspect legacy conversation history: {e}"))?
                    && !self
                        .root
                        .join("trash")
                        .join(format!("{}.session", metadata.id))
                        .exists()
                {
                    items.insert(metadata.id.to_string(), metadata);
                }
            }
            for metadata in sessions.conversation_list()? {
                items.insert(metadata.id.to_string(), metadata);
            }
            let mut conversations = items.into_values().collect::<Vec<_>>();
            conversations.sort_by(|left, right| {
                right
                    .updated_at
                    .cmp(&left.updated_at)
                    .then_with(|| right.created_at.cmp(&left.created_at))
                    .then_with(|| left.id.to_string().cmp(&right.id.to_string()))
            });
            Ok(conversations)
        })
    }

    pub fn rename(&self, id: &ConversationId, title: &str) -> Result<ConversationMetadata, String> {
        self.update_metadata(id, |metadata| {
            metadata.title = title.to_string();
            // A manual title also closes any in-flight automatic title attempt.
            metadata.title_attempted = true;
        })
    }

    pub fn record_title_attempt(
        &self,
        id: &ConversationId,
        title: Option<&str>,
    ) -> Result<ConversationMetadata, String> {
        self.update_metadata(id, |metadata| {
            if !metadata.title_attempted {
                if let Some(title) = title {
                    metadata.title = title.to_string();
                }
            }
            metadata.title_attempted = true;
        })
    }

    pub fn delete(&self, id: &ConversationId) -> Result<PathBuf, String> {
        let _lease = self.acquire_execution(id)?;
        self.compaction_drafts.clear(id)?;
        self.with_exclusive_lock(|| {
            let sessions = self.sessions()?;
            if sessions.conversation(id)?.is_none() {
                let journal = self.stage_existing(id)?;
                journal.activate()?;
            }
            let archive = sessions
                .archive(id)?
                .ok_or_else(|| format!("conversation not found: {id}"))?;
            Ok(archive.path().to_path_buf())
        })
    }
    fn update_metadata(
        &self,
        id: &ConversationId,
        update: impl FnOnce(&mut ConversationMetadata),
    ) -> Result<ConversationMetadata, String> {
        self.with_exclusive_lock(|| {
            let trace = crate::sessions::trace::current();
            let journal = if let Some(trace) =
                trace.filter(|t| t.journal().id() == *id && t.journal().belongs_to(&self.root))
            {
                trace.journal().clone()
            } else {
                self.stage_existing(id)?
            };
            let mut metadata = journal.conversation()?.metadata;
            update(&mut metadata);
            journal.set_conversation_metadata(metadata.clone())?;
            journal.activate()?;
            Ok(journal.conversation()?.metadata)
        })
    }

    fn with_exclusive_lock<T>(
        &self,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let lock_file = self.open_lock()?;
        lock_file
            .lock_exclusive()
            .map_err(|error| format!("failed to lock {}: {error}", self.lock_path().display()))?;
        operation()
    }

    fn with_shared_lock<T>(
        &self,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let lock_file = self.open_lock()?;
        FileExt::lock_shared(&lock_file)
            .map_err(|error| format!("failed to lock {}: {error}", self.lock_path().display()))?;
        operation()
    }

    fn open_lock(&self) -> Result<File, String> {
        create_private_dir_all(&self.root)
            .map_err(|error| format!("failed to create {}: {error}", self.root.display()))?;
        let lock_path = self.lock_path();
        private_file_options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| format!("failed to open {}: {error}", lock_path.display()))
    }

    fn read_index(&self) -> Result<ConversationIndex, String> {
        let path = self.index_path();
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ConversationIndex::default())
            }
            Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
        };
        let index: ConversationIndex = serde_json::from_str(&contents)
            .map_err(|error| format!("failed to parse {}: {error}", path.display()))?;
        if index.version != INDEX_VERSION {
            return Err(format!(
                "failed to parse {}: unsupported version {}",
                path.display(),
                index.version
            ));
        }
        Ok(index)
    }

    fn read_history(&self, path: &Path) -> Result<Vec<ConversationMessage>, String> {
        let file = File::open(path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        BufReader::new(file)
            .lines()
            .enumerate()
            .map(|(line_number, line)| {
                let line = line.map_err(|error| {
                    format!(
                        "failed to read {} line {}: {error}",
                        path.display(),
                        line_number + 1
                    )
                })?;
                serde_json::from_str(&line).map_err(|error| {
                    format!(
                        "failed to parse {} line {}: {error}",
                        path.display(),
                        line_number + 1
                    )
                })
            })
            .collect()
    }

    fn read_activities(
        &self,
        path: &Path,
        durable_message_count: usize,
    ) -> Result<Vec<ActivityTurn>, String> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
        };
        let mut activities = BTreeMap::new();
        for (line_number, line) in BufReader::new(file).lines().enumerate() {
            let line = line.map_err(|error| {
                format!(
                    "failed to read {} line {}: {error}",
                    path.display(),
                    line_number + 1
                )
            })?;
            let activity: ActivityTurn = serde_json::from_str(&line).map_err(|error| {
                format!(
                    "failed to parse {} line {}: {error}",
                    path.display(),
                    line_number + 1
                )
            })?;
            if activity.version != ACTIVITY_VERSION {
                return Err(format!(
                    "failed to parse {} line {}: unsupported version {}",
                    path.display(),
                    line_number + 1,
                    activity.version
                ));
            }
            if activity.assistant_message_index < durable_message_count {
                activities.insert(activity.assistant_message_index, activity);
            }
        }
        Ok(activities.into_values().collect())
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("conversations.json")
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join("conversations.lock")
    }

    fn conversations_dir(&self) -> PathBuf {
        self.root.join("conversations")
    }

    fn activities_dir(&self) -> PathBuf {
        self.root.join("activities")
    }

    fn history_path(&self, id: &ConversationId) -> PathBuf {
        self.conversations_dir().join(format!("{id}.jsonl"))
    }

    fn activity_path(&self, id: &ConversationId) -> PathBuf {
        self.activities_dir().join(format!("{id}.jsonl"))
    }
}

pub fn validate_workspace(path: &Path) -> Result<PathBuf, String> {
    if path.to_str().is_none() {
        return Err("workspace path must contain valid Unicode".into());
    }
    let canonical = fs::canonicalize(path).map_err(|error| {
        format!(
            "workspace does not exist or cannot be accessed ({}): {error}",
            path.display()
        )
    })?;
    if !canonical.is_dir() {
        return Err(format!(
            "workspace must be an existing directory: {}",
            path.display()
        ));
    }
    if canonical.to_str().is_none() {
        return Err("workspace path must contain valid Unicode".to_string());
    }
    Ok(canonical)
}

fn create_private_dir_all(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    // Creation modes never change an existing user-supplied data root.
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path)
}

fn private_file_options() -> OpenOptions {
    #[cfg(unix)]
    {
        let mut options = OpenOptions::new();
        options.mode(0o600);
        options
    }
    #[cfg(not(unix))]
    OpenOptions::new()
}

fn reconcile_metadata(metadata: &mut ConversationMetadata, messages: &[ConversationMessage]) {
    metadata.message_count = messages.len();
    if let Some(message) = messages.last() {
        metadata.updated_at = metadata.updated_at.max(message.created_at);
    }
}

fn save_turn(
    journal: &SessionJournal,
    user: &str,
    inputs: &[TurnInput],
    answer: &str,
    activity: Option<ActivityTurn>,
) -> Result<ConversationMetadata, String> {
    let turn = uuid::Uuid::new_v4().to_string();
    let created = inputs
        .first()
        .map_or_else(Utc::now, |input| input.created_at.min(Utc::now()));
    journal.record(
        &turn,
        "turn_started",
        json!({"input":user,"createdAt":created}),
    )?;
    for input in inputs {
        journal.record(&turn, "user_input_accepted", json!({"input":input}))?;
    }
    let stopped = activity.as_ref().is_some_and(|a| a.interrupted);
    if let Some(activity) = activity {
        journal.record(&turn, "saved_activity", json!({"activity":activity}))?;
    }
    let status = if stopped { "stopped" } else { "succeeded" };
    journal.record(
        &turn,
        "assistant",
        json!({"content":answer,"status":status}),
    )?;
    journal.finish_turn(&turn, status)?;
    journal.activate()?;
    Ok(journal.conversation()?.metadata)
}
