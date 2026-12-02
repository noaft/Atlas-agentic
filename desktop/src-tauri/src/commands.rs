use crate::provider_settings::{
    self, ModelDiscoveryInput, ProviderSettingsPatch, ProviderSettingsView,
};
use atlas_agentic::app::resolve_settings_for_agent;
use atlas_agentic::diagnostics;
use atlas_agentic::process_limits::ProcessLimits;
use atlas_agentic::settings::{ModelSource, ProviderId};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use atlas_agentic::conversations::{
    validate_workspace as validate_workspace_path, ActivityKind, ActivityOutcome, ActivityRecord,
    ActivityTurn, AskCallbacks, Conversation, ConversationAskResult, ConversationId,
    ConversationMessage, ConversationMetadata, ConversationService, ConversationStore, MessageRole,
};
use atlas_agentic::{
    app::{build_runtime_with_settings, list_available_models_with_settings},
    models::ModelInfo,
    permissions::{
        AuthorizationDecision, AuthorizationRequest, PermissionMode, RuntimeStatus, ToolAuthorizer,
        ToolEvent,
    },
    settings::{AtlasSettings, EffectiveSettings, SettingField, SettingsStore},
    workspace::automatic_workspace,
    Runtime,
};
use serde::{Deserialize, Serialize};
use tauri::{ipc::Channel, State};

use crate::requests::ActiveRequests;

type RuntimeFactory =
    Arc<dyn Fn(&Path, &EffectiveSettings) -> Result<Runtime, String> + Send + Sync>;
type AutomaticWorkspaceResolver = Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;

#[derive(Clone)]
pub struct DesktopState {
    store: ConversationStore,
    settings_store: SettingsStore,
    agent_file: PathBuf,
    runtime_factory: RuntimeFactory,
    automatic_workspace_resolver: AutomaticWorkspaceResolver,
    pending_approvals: Arc<PendingApprovals>,
    active_requests: Arc<ActiveRequests>,
    pub(crate) processes: Arc<crate::process_commands::DesktopProcesses>,
    process_settings_lock: Arc<Mutex<()>>,
}

impl DesktopState {
    pub(crate) fn discard_compaction_draft(&self, id: &ConversationId) -> Result<(), String> {
        self.store.discard_compaction_draft(id)
    }
    #[cfg(test)]
    pub fn new(store: ConversationStore) -> Self {
        let settings_store = test_settings_store();
        Self::new_with_settings(store, settings_store)
    }

    #[cfg(test)]
    pub fn new_with_settings(store: ConversationStore, settings_store: SettingsStore) -> Self {
        Self::with_runtime_factory_settings_and_workspace_resolver(
            store,
            settings_store,
            PathBuf::from("agents/atlas.toml"),
            Arc::new(|_, _| Err("Atlas runtime is not configured".to_string())),
            test_automatic_workspace_resolver(),
        )
    }

    pub fn with_runtime_paths(
        store: ConversationStore,
        settings_store: SettingsStore,
        agent_file: PathBuf,
    ) -> Self {
        let runtime_agent_file = agent_file.clone();
        Self::with_runtime_factory_and_settings(
            store,
            settings_store,
            agent_file,
            Arc::new(move |workspace, settings| {
                build_runtime_with_settings(workspace, &runtime_agent_file, settings)
            }),
        )
    }

    #[cfg(test)]
    fn with_runtime_factory(
        store: ConversationStore,
        _history_limit: usize,
        runtime_factory: Arc<dyn Fn() -> Result<Runtime, String> + Send + Sync>,
    ) -> Self {
        let settings_store = test_settings_store();
        Self::with_runtime_factory_settings_and_workspace_resolver(
            store,
            settings_store,
            PathBuf::from("agents/atlas.toml"),
            Arc::new(move |_, _| runtime_factory()),
            test_automatic_workspace_resolver(),
        )
    }

    fn with_runtime_factory_and_settings(
        store: ConversationStore,
        settings_store: SettingsStore,
        agent_file: PathBuf,
        runtime_factory: RuntimeFactory,
    ) -> Self {
        Self::with_runtime_factory_settings_and_workspace_resolver(
            store,
            settings_store,
            agent_file,
            runtime_factory,
            Arc::new(automatic_workspace),
        )
    }

    fn with_runtime_factory_settings_and_workspace_resolver(
        store: ConversationStore,
        settings_store: SettingsStore,
        agent_file: PathBuf,
        runtime_factory: RuntimeFactory,
        automatic_workspace_resolver: AutomaticWorkspaceResolver,
    ) -> Self {
        Self {
            store,
            settings_store,
            agent_file,
            runtime_factory,
            automatic_workspace_resolver,
            pending_approvals: Arc::new(PendingApprovals::default()),
            active_requests: Arc::new(ActiveRequests::default()),
            processes: Arc::new(crate::process_commands::DesktopProcesses::default()),
            process_settings_lock: Arc::new(Mutex::new(())),
        }
    }

    fn settings_with_process_limits(&self) -> Result<AtlasSettings, String> {
        let _guard = self
            .process_settings_lock
            .lock()
            .map_err(|_| "Settings policy unavailable")?;
        let saved = self.settings_store.load()?;
        self.processes.set_limits(saved.processes)?;
        Ok(saved)
    }

    #[cfg(test)]
    fn ask_with_sink(
        &self,
        prompt: &str,
        conversation_id: Option<&ConversationId>,
        workspace_path: Option<&Path>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<ConversationAskResultDto, String> {
        self.ask_with_workspace_and_fallible_sink(
            prompt,
            conversation_id,
            workspace_path,
            &mut |delta| {
                on_delta(delta);
                Ok(())
            },
        )
    }

    #[cfg(test)]
    fn ask_with_workspace_and_fallible_sink(
        &self,
        prompt: &str,
        conversation_id: Option<&ConversationId>,
        workspace_path: Option<&Path>,
        on_delta: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Result<ConversationAskResultDto, String> {
        let mut on_tool_event = |_: &ToolEvent| {};
        self.ask_with_workspace_permission_authorizer_and_fallible_sink(
            prompt,
            conversation_id,
            workspace_path,
            PermissionMode::Ask,
            AskCallbacks {
                authorizer: &atlas_agentic::permissions::AllowAllAuthorizer,
                on_delta,
                on_tool_event: &mut on_tool_event,
            },
        )
    }

    #[cfg(test)]
    fn ask_with_workspace_permission_authorizer_and_fallible_sink(
        &self,
        prompt: &str,
        conversation_id: Option<&ConversationId>,
        workspace_path: Option<&Path>,
        permission_mode: PermissionMode,
        callbacks: AskCallbacks<'_>,
    ) -> Result<ConversationAskResultDto, String> {
        self.ask_with_process_scope(
            prompt,
            conversation_id,
            workspace_path,
            permission_mode,
            callbacks,
            None,
        )
    }

    fn ask_with_process_scope(
        &self,
        prompt: &str,
        conversation_id: Option<&ConversationId>,
        workspace_path: Option<&Path>,
        permission_mode: PermissionMode,
        callbacks: AskCallbacks<'_>,
        process_scope: Option<atlas_agentic::tools::ProcessScope>,
    ) -> Result<ConversationAskResultDto, String> {
        let _request = self.active_requests.acquire(conversation_id)?;
        if let Some(scope) = &process_scope {
            self.processes
                .executions
                .enable_persistence(self.store.data_root().join("tool-executions"))?;
            if let Some(id) = conversation_id {
                self.processes
                    .executions
                    .bind_persistence_owner(scope.id(), &id.to_string())?;
            }
        }
        let _process_lease = process_scope
            .as_ref()
            .map(|scope| self.processes.lease(scope))
            .transpose()?;
        let turn_lease = process_scope
            .as_ref()
            .map(|scope| {
                self.processes
                    .turns
                    .begin_with_cancellation(scope.id(), _request.cancelled.clone())
            })
            .transpose()?;
        let permission_mode = if process_scope.is_some() {
            conversation_id
                .map(|id| {
                    self.store
                        .load(id)
                        .map(|saved| saved.metadata.permission_mode.unwrap_or_default())
                })
                .transpose()?
                .unwrap_or(permission_mode)
        } else {
            permission_mode
        };
        let effective =
            resolve_settings_for_agent(&self.settings_with_process_limits()?, &self.agent_file)?;
        let workspace = self.resolve_workspace(conversation_id, workspace_path, &effective)?;
        let runtime = if prompt.trim_start().starts_with('/') {
            atlas_agentic::app::build_dispatch_runtime(
                &workspace,
                &self.agent_file,
                &effective,
                &self.settings_store,
            )?
        } else {
            (self.runtime_factory)(&workspace, &effective)?
        };
        let runtime = match &process_scope {
            Some(scope) => runtime
                .with_agent_catalog(atlas_agentic::agent_catalog::AgentCatalog::for_settings(
                    &self.settings_store,
                    &workspace,
                ))
                .with_delegation(
                    atlas_agentic::delegation::Delegation::new(
                        &workspace,
                        effective.clone(),
                        self.settings_store.clone(),
                    )?
                    .with_manager(self.processes.agents.clone(), scope.id().into()),
                )
                .with_process_scope(&workspace, scope.clone())
                .with_execution_scope(self.processes.executions.scope(scope.id())),
            None => runtime,
        };
        let runtime = match &turn_lease {
            Some(lease) => runtime.with_turn_control(lease.control()),
            None => runtime,
        };
        let runtime = runtime.with_direct_agent_command(prompt)?;
        let service = ConversationService::new(&runtime, &self.store, effective.history_limit)
            .with_cancellation(&_request.cancelled);
        let service = if let Some(scope) = &process_scope {
            service.with_session_key(scope.id())
        } else {
            service
        };
        let mut result = service
            .ask_with_workspace_permission_authorizer_and_fallible_sink(
                prompt,
                conversation_id,
                Some(workspace.as_path()),
                permission_mode,
                callbacks,
            )
            .map(ConversationAskResultDto::from);
        if let (Some(scope), Ok(result)) = (&process_scope, &mut result) {
            if let Err(error) = self.processes.bind(scope, &parse_id(&result.metadata.id)?) {
                self.processes.executions.close_owner(scope.id());
                self.processes.agents.close_owner(scope.id());
                let _ = scope.close(Duration::from_secs(3));
                result.process_warning = Some(format!("Ownership transfer failed: {error}. Cleanup was requested. Some actions may have completed; inspect before retrying."));
                diagnostics::event(
                    "WARN",
                    "process.scope.transfer_failed",
                    serde_json::json!({}),
                );
            }
        }
        result
    }

    pub(crate) fn validate_process_conversation(
        &self,
        id: Option<&ConversationId>,
    ) -> Result<(), String> {
        if let Some(id) = id {
            self.store.load(id)?;
        }
        Ok(())
    }

    pub(crate) fn shutdown_processes(&self) -> Result<(), String> {
        self.active_requests.cancel_all();
        self.processes.shutdown()
    }

    pub(crate) fn agent_catalog(
        &self,
        conversation_id: Option<&ConversationId>,
        requested: Option<&Path>,
    ) -> Result<atlas_agentic::agent_catalog::AgentCatalog, String> {
        let effective = resolve_settings_for_agent(&self.settings_store.load()?, &self.agent_file)?;
        let workspace = self.resolve_workspace(conversation_id, requested, &effective)?;
        Ok(atlas_agentic::agent_catalog::AgentCatalog::for_settings(
            &self.settings_store,
            &workspace,
        ))
    }

    pub(crate) fn skills_store(
        &self,
        conversation_id: Option<&ConversationId>,
        requested: Option<&Path>,
    ) -> Result<atlas_agentic::skills::SkillStore, String> {
        let effective = resolve_settings_for_agent(&self.settings_store.load()?, &self.agent_file)?;
        let workspace = self.resolve_workspace(conversation_id, requested, &effective)?;
        atlas_agentic::skills::SkillStore::for_settings(&self.settings_store, workspace)
    }

    pub(crate) fn mcp_inspection_context(
        &self,
        id: Option<&ConversationId>,
        requested: Option<&Path>,
        mode: PermissionMode,
    ) -> Result<(PathBuf, PermissionMode), String> {
        let effective = resolve_settings_for_agent(&self.settings_store.load()?, &self.agent_file)?;
        if let Some(id) = id {
            let metadata = self.store.load(id)?.metadata;
            let workspace = match metadata.workspace_path {
                Some(saved) => validate_workspace_path(&saved)?,
                None => self.resolve_default_workspace(&effective)?.0,
            };
            Ok((workspace, metadata.permission_mode.unwrap_or_default()))
        } else {
            Ok((self.resolve_workspace(None, requested, &effective)?, mode))
        }
    }

    fn resolve_workspace(
        &self,
        conversation_id: Option<&ConversationId>,
        requested: Option<&Path>,
        effective: &EffectiveSettings,
    ) -> Result<PathBuf, String> {
        match conversation_id {
            Some(id) => match self.store.load(id)?.metadata.workspace_path {
                Some(saved) => validate_workspace_path(&saved),
                None => self
                    .resolve_default_workspace(effective)
                    .map(|(workspace, _)| workspace),
            },
            None => match requested {
                Some(selected) => validate_workspace_path(selected),
                None => self
                    .resolve_default_workspace(effective)
                    .map(|(workspace, _)| workspace),
            },
        }
    }

    fn resolve_default_workspace(
        &self,
        effective: &EffectiveSettings,
    ) -> Result<(PathBuf, bool), String> {
        match effective.default_workspace.as_deref() {
            Some(configured) => validate_workspace_path(configured).map(|path| (path, false)),
            None => {
                let automatic = (self.automatic_workspace_resolver)()?;
                validate_workspace_path(&automatic).map(|path| (path, true))
            }
        }
    }
}

#[cfg(test)]
fn test_settings_store() -> SettingsStore {
    SettingsStore::at(
        std::env::temp_dir()
            .join(format!("atlas-desktop-test-{}", ConversationId::new()))
            .join("settings.json"),
    )
}

#[cfg(test)]
fn test_automatic_workspace_resolver() -> AutomaticWorkspaceResolver {
    let path = std::env::temp_dir().join(format!(
        "atlas-desktop-test-workspace-{}",
        ConversationId::new()
    ));
    std::fs::create_dir_all(&path).expect("test automatic workspace must be creatable");
    Arc::new(move || Ok(path.clone()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDto {
    pub path: String,
    pub name: String,
}

fn workspace_dto(path: &Path) -> WorkspaceDto {
    WorkspaceDto {
        path: path.display().to_string(),
        name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_else(|| path.to_str().unwrap_or("Workspace"))
            .to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMetadataDto {
    pub id: String,
    pub title: String,
    pub title_attempted: bool,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: usize,
    pub workspace: Option<WorkspaceDto>,
    pub permission_mode: Option<PermissionMode>,
}

impl From<ConversationMetadata> for ConversationMetadataDto {
    fn from(metadata: ConversationMetadata) -> Self {
        Self {
            id: metadata.id.to_string(),
            title: metadata.title,
            title_attempted: metadata.title_attempted,
            created_at: metadata.created_at.to_rfc3339(),
            updated_at: metadata.updated_at.to_rfc3339(),
            message_count: metadata.message_count,
            workspace: metadata.workspace_path.as_deref().map(workspace_dto),
            permission_mode: metadata.permission_mode,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMessageDto {
    pub role: &'static str,
    pub content: String,
    pub created_at: String,
}

impl From<ConversationMessage> for ConversationMessageDto {
    fn from(message: ConversationMessage) -> Self {
        Self {
            role: match message.role {
                MessageRole::User => "user",
                MessageRole::Assistant => "assistant",
            },
            content: message.content,
            created_at: message.created_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationDto {
    pub memory: Option<atlas_agentic::conversations::MemoryCheckpoint>,
    pub metadata: ConversationMetadataDto,
    pub messages: Vec<ConversationMessageDto>,
    pub activities: Vec<ActivityTurnDto>,
}

impl From<Conversation> for ConversationDto {
    fn from(conversation: Conversation) -> Self {
        Self {
            memory: conversation.memory,
            metadata: conversation.metadata.into(),
            messages: conversation.messages.into_iter().map(Into::into).collect(),
            activities: conversation
                .activities
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRecordDto {
    pub sequence: u32,
    pub kind: ActivityKind,
    pub tool: Option<String>,
    pub arguments: Option<String>,
    pub outcome: Option<ActivityOutcome>,
    pub summary: String,
    pub details: Option<String>,
    pub created_at: String,
}

impl From<ActivityRecord> for ActivityRecordDto {
    fn from(record: ActivityRecord) -> Self {
        Self {
            sequence: record.sequence,
            kind: record.kind,
            tool: record.tool,
            arguments: record.arguments,
            outcome: record.outcome,
            summary: record.summary,
            details: record.details,
            created_at: record.created_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityTurnDto {
    pub interrupted: bool,
    pub turn_id: String,
    pub assistant_message_index: usize,
    pub duration_ms: Option<u64>,
    pub records: Vec<ActivityRecordDto>,
    pub usage: Option<atlas_agentic::models::ModelUsage>,
}

impl From<ActivityTurn> for ActivityTurnDto {
    fn from(turn: ActivityTurn) -> Self {
        Self {
            turn_id: turn.turn_id,
            interrupted: turn.interrupted,
            assistant_message_index: turn.assistant_message_index,
            duration_ms: turn.duration_ms,
            usage: turn.usage,
            records: turn.records.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeleteResult {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationAskResultDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub additional_inputs: Vec<atlas_agentic::turns::TurnInput>,
    pub interrupted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistence_warning: Option<String>,
    pub memory: Option<atlas_agentic::conversations::MemoryCheckpoint>,
    pub answer: String,
    pub metadata: ConversationMetadataDto,
    pub activities: Vec<ActivityRecordDto>,
    pub activity_duration_ms: u64,
    pub usage: Option<atlas_agentic::models::ModelUsage>,
    pub created: bool,
}

impl From<ConversationAskResult> for ConversationAskResultDto {
    fn from(result: ConversationAskResult) -> Self {
        Self {
            failure: result.failure,
            additional_inputs: result.additional_inputs,
            interrupted: result.interrupted,
            process_warning: None,
            persistence_warning: result.persistence_warning,
            answer: result.answer,
            memory: result.memory,
            metadata: result.metadata.into(),
            activities: result.activities.into_iter().map(Into::into).collect(),
            activity_duration_ms: result.activity_duration_ms,
            usage: result.usage,
            created: result.created,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", content = "data", rename_all = "camelCase")]
pub enum ChatEvent {
    RequestStarted {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    ModelState {
        generating: bool,
    },
    UserInputAccepted {
        input: atlas_agentic::turns::TurnInput,
    },
    ProgressPreview {
        message: Option<String>,
    },
    Progress {
        message: String,
    },
    ResponseReset,
    Compaction {
        progress: atlas_agentic::conversations::CompactionProgress,
    },
    ContextStatus {
        status: atlas_agentic::runtime::context::ContextStatus,
    },
    Usage {
        usage: Option<atlas_agentic::models::ModelUsage>,
    },
    Delta {
        content: String,
        #[serde(rename = "responseEpoch", skip_serializing_if = "Option::is_none")]
        response_epoch: Option<u64>,
    },
    RuntimeStatus {
        status: RuntimeStatus,
    },
    ToolRequested {
        sequence: u32,
        tool: String,
        arguments: String,
    },
    ApprovalRequested {
        sequence: u32,
        request: AuthorizationRequest,
    },
    ApprovalWaiting {
        id: String,
    },
    ToolDenied {
        sequence: u32,
        tool: String,
        summary: String,
    },
    ToolStarted {
        sequence: u32,
        tool: String,
    },
    ToolFinished {
        sequence: u32,
        tool: String,
        success: bool,
        summary: String,
        details: Option<String>,
    },
}

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct PendingApprovals {
    senders: Mutex<HashMap<String, mpsc::Sender<AuthorizationDecision>>>,
}

impl PendingApprovals {
    fn register(&self, id: &str) -> Result<mpsc::Receiver<AuthorizationDecision>, String> {
        let (sender, receiver) = mpsc::channel();
        let mut senders = self
            .senders
            .lock()
            .map_err(|_| "tool approval registry lock was poisoned".to_string())?;
        match senders.entry(id.to_string()) {
            std::collections::hash_map::Entry::Occupied(_) => {
                return Err(format!("tool approval is already pending: {id}"));
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(sender);
            }
        }
        Ok(receiver)
    }

    fn resolve(&self, id: &str, decision: AuthorizationDecision) -> Result<(), String> {
        let sender = self
            .senders
            .lock()
            .map_err(|_| "tool approval registry lock was poisoned".to_string())?
            .remove(id)
            .ok_or_else(|| format!("unknown or expired tool approval: {id}"))?;
        sender
            .send(decision)
            .map_err(|_| format!("tool approval is no longer active: {id}"))
    }

    fn cancel(&self, id: &str) {
        if let Ok(mut senders) = self.senders.lock() {
            senders.remove(id);
        }
    }

    fn cancel_all(&self) -> Result<(), String> {
        self.senders
            .lock()
            .map_err(|_| "tool approval registry lock was poisoned".to_string())?
            .clear();
        Ok(())
    }

    #[cfg(test)]
    fn wait(
        &self,
        id: &str,
        receiver: mpsc::Receiver<AuthorizationDecision>,
        timeout: Duration,
    ) -> Result<AuthorizationDecision, String> {
        let result = receiver.recv_timeout(timeout);
        self.cancel(id);
        match result {
            Ok(decision) => Ok(decision),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!("tool approval timed out: {id}")),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(format!("tool approval was cancelled: {id}"))
            }
        }
    }
}

struct DesktopAuthorizer {
    turn_owner: Option<(atlas_agentic::turns::TurnManager, String)>,
    approvals: Arc<PendingApprovals>,
    channel: Channel<ChatEvent>,
}

impl ToolAuthorizer for DesktopAuthorizer {
    fn approvals_in_run_view(&self) -> bool {
        true
    }
    fn authorize(&self, request: &AuthorizationRequest) -> Result<AuthorizationDecision, String> {
        let receiver = self.approvals.register(&request.id)?;
        let deadline = Instant::now() + APPROVAL_TIMEOUT;
        loop {
            if let Some((turns, owner)) = &self.turn_owner {
                if turns.is_cancelled(owner) || turns.has_pending(owner) {
                    self.approvals.cancel(&request.id);
                    return Err("Request cancelled or updated before tool approval".into());
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.approvals.cancel(&request.id);
                return Err(format!("tool approval timed out: {}", request.id));
            }
            match receiver.recv_timeout(remaining.min(Duration::from_millis(250))) {
                Ok(decision) => {
                    self.approvals.cancel(&request.id);
                    return Ok(decision);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.approvals.cancel(&request.id);
                    return Err(format!("tool approval was cancelled: {}", request.id));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self
                        .channel
                        .send(ChatEvent::ApprovalWaiting {
                            id: request.id.clone(),
                        })
                        .is_err()
                    {
                        self.approvals.cancel(&request.id);
                        return Err(format!("tool approval channel closed: {}", request.id));
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsViewDto {
    pub compaction: atlas_agentic::settings::CompactionSettings,
    pub compaction_defaults: atlas_agentic::sessions::compaction::EventCompactionPolicy,
    pub provider: ProviderId,
    pub source: Option<ModelSource>,
    pub providers: Vec<ProviderSettingsView>,
    pub model_limits: std::collections::BTreeMap<String, atlas_agentic::models::ModelLimits>,
    pub api_key_source: &'static str,
    pub base_url: String,
    pub model: String,
    pub active_model: String,
    pub history_limit: usize,
    pub default_workspace: Option<WorkspaceDto>,
    pub default_workspace_automatic: bool,
    pub default_workspace_error: Option<String>,
    pub default_permission_mode: PermissionMode,
    pub process_limits: ProcessLimits,
    pub environment_overrides: Vec<&'static str>,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSettingsInput {
    #[serde(default)]
    pub compaction: Option<atlas_agentic::settings::CompactionSettingsPatch>,
    #[serde(default)]
    pub selected_provider: Option<ProviderId>,
    #[serde(default)]
    pub profile_patches: Vec<ProviderSettingsPatch>,
    #[serde(default)]
    pub model_limits:
        Option<std::collections::BTreeMap<String, atlas_agentic::models::ModelLimits>>,
    pub api_key: Option<String>,
    pub clear_api_key: bool,
    pub base_url: String,
    pub model: String,
    pub history_limit: usize,
    pub default_workspace_path: Option<String>,
    pub default_permission_mode: PermissionMode,
    #[serde(default)]
    pub process_limits: Option<ProcessLimits>,
}

fn load_settings_impl(state: &DesktopState) -> Result<SettingsViewDto, String> {
    let saved = state.settings_with_process_limits()?;
    let effective = resolve_settings_for_agent(&saved, &state.agent_file)?;
    let (default_workspace, default_workspace_automatic, default_workspace_error) =
        match effective.default_workspace.as_deref() {
            Some(configured) => match validate_workspace_path(configured) {
                Ok(workspace) => (Some(workspace_dto(&workspace)), false, None),
                Err(error) => (Some(workspace_dto(configured)), false, Some(error)),
            },
            None => match (state.automatic_workspace_resolver)() {
                Ok(workspace) => match validate_workspace_path(&workspace) {
                    Ok(workspace) => (Some(workspace_dto(&workspace)), true, None),
                    Err(error) => (None, true, Some(error)),
                },
                Err(error) => (None, true, Some(error)),
            },
        };
    let mut view = settings_view(
        &saved,
        effective,
        default_workspace,
        default_workspace_automatic,
        default_workspace_error,
    );
    if let Ok(definition) =
        atlas_agentic::agents::LocalAgentDefinition::from_file(&state.agent_file)
    {
        view.compaction_defaults = definition.event_compaction;
    }
    Ok(view)
}

fn settings_view(
    saved: &AtlasSettings,
    effective: EffectiveSettings,
    default_workspace: Option<WorkspaceDto>,
    default_workspace_automatic: bool,
    default_workspace_error: Option<String>,
) -> SettingsViewDto {
    let api_key_source = if effective
        .environment_overrides
        .contains(&SettingField::ApiKey)
    {
        "environment"
    } else if saved.provider_profile(effective.provider).api_key.is_some() {
        "settings"
    } else {
        "missing"
    };
    let environment_overrides = effective
        .environment_overrides
        .iter()
        .map(|field| match field {
            SettingField::Provider => "provider",
            SettingField::ApiKey => "apiKey",
            SettingField::BaseUrl => "baseUrl",
            SettingField::Model => "model",
            SettingField::HistoryLimit => "historyLimit",
        })
        .collect();
    let profile = saved.provider_profile(effective.provider);
    SettingsViewDto {
        compaction: saved.compaction.clone(),
        compaction_defaults: Default::default(),
        provider: effective.provider,
        source: effective.source.clone(),
        providers: provider_settings::views(saved),
        api_key_source,
        base_url: profile.base_url,
        model: profile.model.unwrap_or_default(),
        active_model: effective.model.clone(),
        history_limit: saved.conversation.history_limit,
        model_limits: effective.model_limits.clone(),
        default_workspace,
        default_workspace_automatic,
        default_workspace_error,
        default_permission_mode: saved.permissions.default_mode,
        process_limits: saved.processes,
        environment_overrides,
    }
}

fn save_settings_impl(
    input: SaveSettingsInput,
    state: &DesktopState,
) -> Result<SettingsViewDto, String> {
    if input.clear_api_key && input.api_key.is_some() {
        return Err("cannot set and clear the API key in the same save".to_string());
    }
    {
        let _guard = state
            .process_settings_lock
            .lock()
            .map_err(|_| "Settings policy unavailable")?;
        let saved = state.settings_store.update(|saved| {
            if input.selected_provider.is_some() || !input.profile_patches.is_empty() {
                if saved
                    .resolve_from_env()?
                    .environment_overrides
                    .contains(&SettingField::Provider)
                    && input.selected_provider != Some(saved.resolve_from_env()?.provider)
                {
                    return Err("provider is controlled by ATLAS_PROVIDER".into());
                }
                let mut seen = std::collections::BTreeSet::new();
                for patch in &input.profile_patches {
                    if !seen.insert(patch.provider) {
                        return Err("Duplicate provider settings patch".into());
                    }
                    provider_settings::apply_profile(saved, patch)?;
                }
                if let Some(provider) = input.selected_provider {
                    saved.selected_provider = Some(provider);
                }
                saved.conversation.history_limit = input.history_limit;
            } else {
                if input.clear_api_key {
                    saved.deepseek.api_key = None;
                } else if let Some(api_key) = input.api_key {
                    if api_key.trim().is_empty() {
                        return Err("DeepSeek API key cannot be blank".to_string());
                    }
                    saved.deepseek.api_key = Some(api_key);
                }
                saved.deepseek.base_url = input.base_url;
                saved.deepseek.model = input.model;
                saved.conversation.history_limit = input.history_limit;
                if let Some(limits) = &input.model_limits {
                    saved.conversation.model_limits = limits.clone();
                }
            }
            if let Some(patch) = input.compaction {
                saved.compaction.apply(patch)?;
            }
            saved.workspace.default_path = input
                .default_workspace_path
                .as_deref()
                .map(Path::new)
                .map(validate_workspace_path)
                .transpose()?;
            saved.permissions.default_mode = input.default_permission_mode;
            if let Some(limits) = input.process_limits {
                saved.processes = limits;
            }
            Ok(())
        })?;
        state.processes.set_limits(saved.processes)?;
    }
    load_settings_impl(state)
}

fn list_models_impl(state: &DesktopState) -> Result<Vec<ModelInfo>, String> {
    let settings = resolve_settings_for_agent(&state.settings_store.load()?, &state.agent_file)?;
    list_available_models_with_settings(&state.agent_file, &settings)
}

async fn list_models_in_background(state: DesktopState) -> Result<Vec<ModelInfo>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        diagnostics::run("desktop.list_models", serde_json::json!({}), || {
            list_models_impl(&state)
        })
    })
    .await
    .map_err(|error| format!("Atlas model list worker failed: {error}"))?
}

#[cfg(test)]
fn set_model_impl(model: &str, state: &DesktopState) -> Result<SettingsViewDto, String> {
    set_model_for_source(model, None, state)
}
fn set_model_for_source(
    model: &str,
    source: Option<&ModelSource>,
    state: &DesktopState,
) -> Result<SettingsViewDto, String> {
    let model = model.trim();
    if model.is_empty() {
        return Err("Provider model cannot be blank".into());
    }
    state.settings_store.update(|saved| {
        let effective = resolve_settings_for_agent(saved, &state.agent_file)?;
        if let Some(source) = source {
            if effective.source.as_ref() != Some(source) {
                return Err("Provider changed; reload models before selecting a model".into());
            }
        }
        if effective
            .environment_overrides
            .contains(&SettingField::Model)
        {
            return Err(format!(
                "model is controlled by {}_MODEL",
                effective.provider.descriptor().env_prefix
            ));
        }
        if effective.provider == ProviderId::Deepseek && source.is_none() {
            saved.deepseek.model = model.into();
        } else {
            let mut profile = saved.provider_profile(effective.provider);
            profile.model = Some(model.into());
            if effective.provider == ProviderId::Deepseek {
                saved.deepseek.model = model.into();
            }
            saved
                .providers
                .insert(effective.provider.as_str().into(), profile);
        }
        Ok(())
    })?;
    load_settings_impl(state)
}

fn validate_workspace_impl(path: &str) -> Result<WorkspaceDto, String> {
    validate_workspace_path(Path::new(path)).map(|path| workspace_dto(&path))
}

fn assign_workspace_impl(
    id: &str,
    path: &str,
    state: &DesktopState,
) -> Result<ConversationMetadataDto, String> {
    state
        .store
        .assign_workspace(&parse_id(id)?, Path::new(path))
        .map(Into::into)
}

fn set_permission_mode_impl(
    id: &str,
    permission_mode: PermissionMode,
    state: &DesktopState,
) -> Result<ConversationMetadataDto, String> {
    state
        .store
        .set_permission_mode(&parse_id(id)?, permission_mode)
        .map(Into::into)
}

fn parse_id(id: &str) -> Result<ConversationId, String> {
    ConversationId::parse(id)
}

fn list_impl(state: &DesktopState) -> Result<Vec<ConversationMetadataDto>, String> {
    state
        .store
        .list()
        .map(|items| items.into_iter().map(Into::into).collect())
}

fn load_impl(id: &str, state: &DesktopState) -> Result<ConversationDto, String> {
    state.store.load(&parse_id(id)?).map(Into::into)
}

fn rename_impl(
    id: &str,
    title: &str,
    state: &DesktopState,
) -> Result<ConversationMetadataDto, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("conversation title cannot be empty".to_string());
    }
    state.store.rename(&parse_id(id)?, title).map(Into::into)
}

fn delete_impl(id: &str, state: &DesktopState) -> Result<DeleteResult, String> {
    let id = parse_id(id)?;
    let _request = state.active_requests.acquire(Some(&id))?;
    state
        .processes
        .executions
        .enable_persistence(state.store.data_root().join("tool-executions"))?;
    state.processes.delete(&id)?;
    state.store.delete(&id)?;
    Ok(DeleteResult { id: id.to_string() })
}

pub(crate) async fn run_blocking<T: Send + 'static>(
    name: &'static str,
    operation: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        diagnostics::run(name, serde_json::json!({}), operation)
    })
    .await
    .map_err(|error| format!("Atlas desktop worker failed: {error}"))?
}

#[tauri::command]
pub async fn list_conversations(
    state: State<'_, DesktopState>,
) -> Result<Vec<ConversationMetadataDto>, String> {
    let state = state.inner().clone();
    run_blocking("desktop.list_conversations", move || list_impl(&state)).await
}

#[tauri::command]
pub async fn load_conversation(
    id: String,
    state: State<'_, DesktopState>,
) -> Result<ConversationDto, String> {
    let state = state.inner().clone();
    run_blocking("desktop.load_conversation", move || load_impl(&id, &state)).await
}

#[tauri::command]
pub async fn load_compaction(
    id: String,
    state: State<'_, DesktopState>,
) -> Result<atlas_agentic::sessions::compaction::CompactionView, String> {
    let state = state.inner().clone();
    run_blocking("desktop.load_compaction", move || {
        state.store.compaction_view(&parse_id(&id)?)
    })
    .await
}

#[tauri::command]
pub async fn rename_conversation(
    id: String,
    title: String,
    state: State<'_, DesktopState>,
) -> Result<ConversationMetadataDto, String> {
    let state = state.inner().clone();
    run_blocking("desktop.rename_conversation", move || {
        rename_impl(&id, &title, &state)
    })
    .await
}

#[tauri::command]
pub async fn delete_conversation(
    id: String,
    state: State<'_, DesktopState>,
) -> Result<DeleteResult, String> {
    let state = state.inner().clone();
    run_blocking("desktop.delete_conversation", move || {
        delete_impl(&id, &state)
    })
    .await
}

#[tauri::command]
pub async fn load_settings(state: State<'_, DesktopState>) -> Result<SettingsViewDto, String> {
    let state = state.inner().clone();
    run_blocking("desktop.load_settings", move || load_settings_impl(&state)).await
}

#[tauri::command]
pub async fn save_settings(
    input: SaveSettingsInput,
    state: State<'_, DesktopState>,
) -> Result<SettingsViewDto, String> {
    let state = state.inner().clone();
    run_blocking("desktop.save_settings", move || {
        save_settings_impl(input, &state)
    })
    .await
}

#[tauri::command]
pub async fn list_models(
    request: Option<ModelDiscoveryInput>,
    state: State<'_, DesktopState>,
) -> Result<Vec<ModelInfo>, String> {
    if let Some(input) = request {
        let state = state.inner().clone();
        run_blocking("desktop.list_models", move || {
            provider_settings::discover(&state.settings_store.load()?, &input)
        })
        .await
    } else {
        list_models_in_background(state.inner().clone()).await
    }
}

#[tauri::command]
pub async fn set_model(
    model: String,
    source: Option<ModelSource>,
    state: State<'_, DesktopState>,
) -> Result<SettingsViewDto, String> {
    let state = state.inner().clone();
    run_blocking("desktop.set_model", move || {
        set_model_for_source(&model, source.as_ref(), &state)
    })
    .await
}

#[tauri::command]
pub async fn validate_workspace(path: String) -> Result<WorkspaceDto, String> {
    run_blocking("desktop.validate_workspace", move || {
        validate_workspace_impl(&path)
    })
    .await
}

#[tauri::command]
pub async fn assign_conversation_workspace(
    id: String,
    path: String,
    state: State<'_, DesktopState>,
) -> Result<ConversationMetadataDto, String> {
    let state = state.inner().clone();
    run_blocking("desktop.assign_workspace", move || {
        assign_workspace_impl(&id, &path, &state)
    })
    .await
}

#[tauri::command]
pub async fn set_conversation_permission_mode(
    id: String,
    permission_mode: PermissionMode,
    state: State<'_, DesktopState>,
) -> Result<ConversationMetadataDto, String> {
    let state = state.inner().clone();
    run_blocking("desktop.set_permission_mode", move || {
        set_permission_mode_impl(&id, permission_mode, &state)
    })
    .await
}

#[tauri::command]
pub fn resolve_tool_approval(
    id: String,
    allow: bool,
    state: State<'_, DesktopState>,
) -> Result<(), String> {
    state.pending_approvals.resolve(
        &id,
        if allow {
            AuthorizationDecision::Allow
        } else {
            AuthorizationDecision::Deny
        },
    )
}

#[tauri::command]
pub fn cancel_tool_approvals(state: State<'_, DesktopState>) -> Result<(), String> {
    state.pending_approvals.cancel_all()
}

struct DesktopAskCallbacks<A, F, E> {
    authorizer: A,
    on_delta: F,
    on_tool_event: E,
}

#[cfg(test)]
async fn ask_in_background<A, F, E>(
    prompt: String,
    conversation_id: Option<String>,
    workspace_path: Option<String>,
    permission_mode: PermissionMode,
    state: DesktopState,
    callbacks: DesktopAskCallbacks<A, F, E>,
) -> Result<ConversationAskResultDto, String>
where
    A: ToolAuthorizer + Send + 'static,
    F: FnMut(&str) -> Result<(), String> + Send + 'static,
    E: FnMut(&ToolEvent) + Send + 'static,
{
    ask_in_background_scoped(
        prompt,
        conversation_id,
        workspace_path,
        permission_mode,
        state,
        None,
        callbacks,
    )
    .await
}

async fn ask_in_background_scoped<A, F, E>(
    prompt: String,
    conversation_id: Option<String>,
    workspace_path: Option<String>,
    permission_mode: PermissionMode,
    state: DesktopState,
    process_scope: Option<atlas_agentic::tools::ProcessScope>,
    callbacks: DesktopAskCallbacks<A, F, E>,
) -> Result<ConversationAskResultDto, String>
where
    A: ToolAuthorizer + Send + 'static,
    F: FnMut(&str) -> Result<(), String> + Send + 'static,
    E: FnMut(&ToolEvent) + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || {
        diagnostics::run(
            "desktop.ask",
            serde_json::json!({"conversationId": conversation_id}),
            || {
                let DesktopAskCallbacks {
                    authorizer,
                    mut on_delta,
                    mut on_tool_event,
                } = callbacks;
                let conversation_id = conversation_id.as_deref().map(parse_id).transpose()?;
                state.ask_with_process_scope(
                    &prompt,
                    conversation_id.as_ref(),
                    workspace_path.as_deref().map(Path::new),
                    permission_mode,
                    AskCallbacks {
                        authorizer: &authorizer,
                        on_delta: &mut on_delta,
                        on_tool_event: &mut on_tool_event,
                    },
                    process_scope,
                )
            },
        )
    })
    .await
    .map_err(|error| format!("Atlas ask worker failed: {error}"))?
}

#[tauri::command]
pub fn cancel_compaction(id: String, state: State<'_, DesktopState>) -> Result<(), String> {
    let id = parse_id(&id)?;
    state.active_requests.cancel(&id)?;
    state.discard_compaction_draft(&id)
}

#[tauri::command]
pub fn list_tasks() -> Vec<atlas_agentic::tasks::TaskDescriptor> {
    atlas_agentic::tasks::TaskRegistry::builtins().descriptors()
}

fn execute_task(
    task: atlas_agentic::tasks::TaskRequest,
    state: &DesktopState,
    on_progress: &mut dyn FnMut(atlas_agentic::conversations::CompactionProgress),
) -> Result<atlas_agentic::tasks::TaskResult, String> {
    let registry = atlas_agentic::tasks::TaskRegistry::builtins();
    registry.validate(&task)?;
    let request = state
        .active_requests
        .acquire(task.conversation_id.as_ref())?;
    let effective = resolve_settings_for_agent(&state.settings_store.load()?, &state.agent_file)?;
    let workspace = state.resolve_workspace(task.conversation_id.as_ref(), None, &effective)?;
    let runtime = (state.runtime_factory)(&workspace, &effective)?;
    let service = ConversationService::new(&runtime, &state.store, effective.history_limit);
    registry.run(task, &service, Some(&request.cancelled), on_progress)
}

#[tauri::command]
pub async fn run_task(
    request: atlas_agentic::tasks::TaskRequest,
    channel: Channel<ChatEvent>,
    state: State<'_, DesktopState>,
) -> Result<atlas_agentic::tasks::TaskResult, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let context = serde_json::json!({"taskId": request.task_id, "conversationId": request.conversation_id});
        diagnostics::run("desktop.run_task", context, || {
            execute_task(request, &state, &mut |progress| {
                let _ = channel.send(ChatEvent::Compaction { progress });
            })
        })
    })
    .await
    .map_err(|error| format!("Task worker failed: {error}"))?
}

#[tauri::command]
pub async fn compact_conversation(
    id: String,
    channel: Channel<ChatEvent>,
    state: State<'_, DesktopState>,
) -> Result<atlas_agentic::conversations::CompactionResult, String> {
    use atlas_agentic::tasks::{TaskOutcome, TaskRequest, COMPACT_TASK_ID};
    let result = run_task(
        TaskRequest {
            task_id: COMPACT_TASK_ID.into(),
            arguments: serde_json::json!({}),
            conversation_id: Some(parse_id(&id)?),
        },
        channel,
        state,
    )
    .await?;
    let TaskOutcome::Compaction(result) = result.outcome;
    Ok(result)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)] // Preserve flat chat IPC; window, state and channel are native injections.
pub async fn ask(
    prompt: String,
    conversation_id: Option<String>,
    workspace_path: Option<String>,
    permission_mode: PermissionMode,
    channel: Channel<ChatEvent>,
    process_client: String,
    process_scope_id: Option<String>,
    window: tauri::WebviewWindow,
    state: State<'_, DesktopState>,
) -> Result<ConversationAskResultDto, String> {
    let context = crate::process_commands::ProcessContext {
        conversation_id: conversation_id.as_deref().map(parse_id).transpose()?,
        scope_id: process_scope_id,
    };
    let process_state = state.inner().clone();
    let label = window.label().to_string();
    let (process_scope, conversation_id) = run_blocking("desktop.ask_process_scope", move || {
        let context = process_state
            .processes
            .request_context(&label, &process_client, context)?;
        process_state.validate_process_conversation(context.conversation_id.as_ref())?;
        let scope = process_state
            .processes
            .resolve(&label, &process_client, &context)?;
        Ok((scope, context.conversation_id.map(|id| id.to_string())))
    })
    .await?;
    let turn_owner = (
        state.processes.turns.clone(),
        process_scope.id().to_string(),
    );
    let authorizer = DesktopAuthorizer {
        turn_owner: Some(turn_owner.clone()),
        approvals: state.pending_approvals.clone(),
        channel: channel.clone(),
    };
    let delta_channel = channel.clone();
    let delta_turn = turn_owner.clone();
    ask_in_background_scoped(
        prompt,
        conversation_id,
        workspace_path,
        permission_mode,
        state.inner().clone(),
        Some(process_scope),
        DesktopAskCallbacks {
            authorizer,
            on_delta: move |delta: &str| {
                delta_channel
                    .send(ChatEvent::Delta {
                        content: delta.to_string(),
                        response_epoch: delta_turn.0.response_epoch(&delta_turn.1),
                    })
                    .map_err(|error| {
                        delta_turn.0.close_owner(&delta_turn.1);
                        format!("failed to stream response: {error}")
                    })
            },
            on_tool_event: move |event: &ToolEvent| {
                let event = match event {
                    ToolEvent::RequestStarted { request_id } => ChatEvent::RequestStarted {
                        request_id: request_id.clone(),
                    },
                    ToolEvent::ModelState { generating } => ChatEvent::ModelState {
                        generating: *generating,
                    },
                    ToolEvent::UserInputAccepted { input } => ChatEvent::UserInputAccepted {
                        input: input.clone(),
                    },
                    ToolEvent::ProgressPreview { message } => ChatEvent::ProgressPreview {
                        message: message.clone(),
                    },
                    ToolEvent::Progress { message } => ChatEvent::Progress {
                        message: message.clone(),
                    },
                    ToolEvent::ResponseReset => ChatEvent::ResponseReset,
                    ToolEvent::Compaction { progress } => ChatEvent::Compaction {
                        progress: progress.clone(),
                    },
                    ToolEvent::ContextStatus { status } => ChatEvent::ContextStatus {
                        status: status.clone(),
                    },
                    ToolEvent::Usage { usage } => ChatEvent::Usage {
                        usage: usage.clone(),
                    },
                    ToolEvent::Status { status } => ChatEvent::RuntimeStatus {
                        status: status.clone(),
                    },
                    ToolEvent::Requested {
                        sequence,
                        tool,
                        arguments,
                    } => ChatEvent::ToolRequested {
                        sequence: *sequence,
                        tool: tool.clone(),
                        arguments: arguments.clone(),
                    },
                    ToolEvent::ApprovalRequested { sequence, request } => {
                        ChatEvent::ApprovalRequested {
                            sequence: *sequence,
                            request: request.clone(),
                        }
                    }
                    ToolEvent::Denied {
                        sequence,
                        tool,
                        summary,
                    } => ChatEvent::ToolDenied {
                        sequence: *sequence,
                        tool: tool.clone(),
                        summary: summary.clone(),
                    },
                    ToolEvent::Started { sequence, tool } => ChatEvent::ToolStarted {
                        sequence: *sequence,
                        tool: tool.clone(),
                    },
                    ToolEvent::Finished {
                        sequence,
                        tool,
                        success,
                        summary,
                        details,
                    } => ChatEvent::ToolFinished {
                        sequence: *sequence,
                        tool: tool.clone(),
                        success: *success,
                        summary: summary.clone(),
                        details: details.clone(),
                    },
                };
                if channel.send(event).is_err() {
                    turn_owner.0.close_owner(&turn_owner.1);
                }
            },
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        ffi::OsString,
        io::{Read, Write},
        net::TcpListener,
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex, MutexGuard, OnceLock,
        },
        time::Duration,
    };

    use atlas_agentic::{
        agents::{Agent, AgentRegistry, LocalAgent, LocalAgentDefinition},
        conversations::{
            ActivityCollector, ConversationAskResult, ConversationId, ConversationMessage,
            ConversationStore,
        },
        models::deepseek::{DeepSeekConfig, DeepSeekProvider},
        permissions::{
            AuthorizationDecision, AuthorizationRequest, PermissionMode, RuntimeStatus,
            ToolAuthorizer, ToolEvent, ToolRisk,
        },
        settings::{AtlasSettings, SettingsStore},
        tools::ToolDefinition,
        Runtime,
    };
    use tempfile::TempDir;

    use super::{
        ask_in_background, delete_impl, list_impl, list_models_in_background, load_impl,
        load_settings_impl, rename_impl, save_settings_impl, set_model_impl, settings_view,
        validate_workspace_impl, ChatEvent, ConversationAskResultDto, DesktopAskCallbacks,
        DesktopState, PendingApprovals, SaveSettingsInput,
    };

    #[test]
    fn agent_command_catalog_uses_saved_workspace_instead_of_frontend_path() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("workspace");
        let foreign = directory.path().join("foreign");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&foreign).unwrap();
        let store = ConversationStore::at(directory.path().join("data"));
        let metadata = store
            .create_turn_with_inputs_and_activity(
                "question",
                &[],
                "answer",
                Some(&workspace),
                Some(PermissionMode::Ask),
                ActivityCollector::new().into_unassociated_turn(),
            )
            .unwrap();
        let settings = SettingsStore::at(directory.path().join("config/settings.json"));
        let state = DesktopState::new_with_settings(store, settings.clone());
        let definition = |name: &str| {
            serde_json::from_value(serde_json::json!({
            "name": name, "display_name": name, "description": "For this workspace", "system_prompt": "Do the task"
        })).unwrap()
        };
        atlas_agentic::agent_catalog::AgentCatalog::for_settings(&settings, &workspace)
            .create("project", definition("local"))
            .unwrap();
        atlas_agentic::agent_catalog::AgentCatalog::for_settings(&settings, &foreign)
            .create("project", definition("foreign"))
            .unwrap();
        let commands = state
            .agent_catalog(Some(&metadata.id), Some(&foreign))
            .unwrap()
            .command_catalog()
            .unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, "local");
    }

    pub(super) fn environment_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
    }

    #[test]
    fn compaction_progress_and_context_status_use_the_frontend_contract() {
        let event = serde_json::to_value(ChatEvent::Compaction {
            progress: atlas_agentic::conversations::CompactionProgress {
                completed_blocks: 1,
                total_blocks: 3,
            },
        })
        .unwrap();
        assert_eq!(event["event"], "compaction");
        assert_eq!(event["data"]["progress"]["completedBlocks"], 1);
        assert_eq!(event["data"]["progress"]["totalBlocks"], 3);
        let status = serde_json::to_value(ChatEvent::ContextStatus {
            status: atlas_agentic::runtime::context::ContextStatus {
                available: false,
                message: "Unknown capacity".into(),
                estimated: false,
                input_tokens: None,
                max_tokens: None,
            },
        })
        .unwrap();
        assert_eq!(status["event"], "contextStatus");
        assert_eq!(status["data"]["status"]["available"], false);
    }

    #[test]
    fn usage_events_and_saved_activity_expose_the_same_camel_case_reading() {
        let usage = atlas_agentic::models::ModelUsage {
            source: None,
            model: "test-model".into(),
            input_tokens: 1200,
            output_tokens: 300,
            total_tokens: 1500,
        };
        let event = serde_json::to_value(ChatEvent::Usage {
            usage: Some(usage.clone()),
        })
        .unwrap();
        assert_eq!(event["event"], "usage");
        assert_eq!(event["data"]["usage"]["inputTokens"], 1200);
        assert_eq!(event["data"]["usage"]["outputTokens"], 300);
        assert_eq!(event["data"]["usage"]["totalTokens"], 1500);
        let mut turn = ActivityCollector::new().into_unassociated_turn();
        turn.usage = Some(usage);
        let dto = super::ActivityTurnDto::from(turn);
        let saved = serde_json::to_value(dto).unwrap();
        assert_eq!(saved["usage"], event["data"]["usage"]);
    }

    #[test]
    fn live_chat_events_match_the_shared_frontend_wire_fixture() {
        let events = vec![
            ChatEvent::RequestStarted {
                request_id: "wire-turn".into(),
            },
            ChatEvent::ModelState { generating: true },
            ChatEvent::Delta {
                content: "Đang tìm…".into(),
                response_epoch: Some(7),
            },
            ChatEvent::ModelState { generating: false },
        ];
        let expected: serde_json::Value = serde_json::from_str(include_str!(
            "../../src/test-fixtures/live-chat-events.json"
        ))
        .unwrap();
        assert_eq!(serde_json::to_value(events).unwrap(), expected);
        assert_eq!(
            serde_json::to_value(ChatEvent::Delta {
                content: "legacy".into(),
                response_epoch: None
            })
            .unwrap(),
            serde_json::json!({"event":"delta","data":{"content":"legacy"}})
        );
    }

    #[test]
    fn approval_events_serialize_with_the_desktop_contract() {
        let request = AuthorizationRequest::new(
            "delete_file",
            r#"{"path":"note.txt"}"#.to_string(),
            ToolRisk::Destructive,
        );
        let json = serde_json::to_value(ChatEvent::ApprovalRequested {
            sequence: 4,
            request: request.clone(),
        })
        .unwrap();

        assert_eq!(json["event"], "approvalRequested");
        assert_eq!(json["data"]["request"]["id"], request.id);
        assert_eq!(json["data"]["request"]["tool"], "delete_file");
        assert_eq!(json["data"]["sequence"], 4);
        assert_eq!(
            serde_json::to_value(ChatEvent::ToolStarted {
                sequence: 4,
                tool: "delete_file".to_string()
            })
            .unwrap()["event"],
            "toolStarted"
        );
    }

    #[test]
    fn response_reset_event_has_the_frontend_contract() {
        assert_eq!(
            serde_json::to_value(ChatEvent::ResponseReset).unwrap(),
            serde_json::json!({"event": "responseReset"})
        );
    }

    #[test]
    fn progress_event_has_the_frontend_contract() {
        assert_eq!(
            serde_json::to_value(ChatEvent::Progress {
                message: "Inspecting files".into()
            })
            .unwrap(),
            serde_json::json!({"event":"progress", "data":{"message":"Inspecting files"}})
        );
    }

    #[test]
    fn progress_preview_event_has_the_frontend_contract() {
        for message in [Some("Inspecting".to_string()), None] {
            assert_eq!(
                serde_json::to_value(ChatEvent::ProgressPreview {
                    message: message.clone()
                })
                .unwrap(),
                serde_json::json!({"event":"progressPreview", "data":{"message":message}})
            );
        }
    }

    #[test]
    fn detailed_activity_events_serialize_with_camel_case_contract() {
        let events = [
            ChatEvent::RuntimeStatus {
                status: RuntimeStatus::Thinking,
            },
            ChatEvent::ToolRequested {
                sequence: 2,
                tool: "search_files".to_string(),
                arguments: r#"{"query":"needle"}"#.to_string(),
            },
            ChatEvent::ToolDenied {
                sequence: 2,
                tool: "search_files".to_string(),
                summary: "search_files was denied".to_string(),
            },
            ChatEvent::ToolFinished {
                sequence: 3,
                tool: "search_files".to_string(),
                success: false,
                summary: "search_files failed".to_string(),
                details: Some("bounded details".to_string()),
            },
        ];

        let json = events
            .into_iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(json[0]["event"], "runtimeStatus");
        assert_eq!(json[0]["data"]["status"], "thinking");
        assert_eq!(json[1]["event"], "toolRequested");
        assert_eq!(json[1]["data"]["sequence"], 2);
        assert_eq!(json[2]["event"], "toolDenied");
        assert_eq!(json[3]["data"]["details"], "bounded details");
    }

    #[test]
    fn persisted_and_completed_activity_convert_to_desktop_dtos() {
        let (_data, store, state) = fixture();
        let mut collector = ActivityCollector::new();
        collector.status("Thinking");
        let mut activity = collector.into_unassociated_turn();
        activity.duration_ms = Some(72_000);
        let metadata = store
            .create_turn_with_activity("question", "answer", None, None, activity)
            .unwrap();

        let loaded = load_impl(&metadata.id.to_string(), &state).unwrap();

        assert_eq!(loaded.activities.len(), 1);
        assert_eq!(loaded.activities[0].assistant_message_index, 1);
        assert_eq!(loaded.activities[0].duration_ms, Some(72_000));
        assert_eq!(loaded.activities[0].records[0].summary, "Thinking");

        let completed: ConversationAskResultDto = ConversationAskResult {
            failure: None,
            additional_inputs: Vec::new(),
            interrupted: false,
            memory: None,
            answer: "answer".to_string(),
            metadata,
            activities: Vec::new(),
            activity_duration_ms: 72_000,
            usage: None,
            created: true,
            persistence_warning: None,
        }
        .into();
        assert_eq!(completed.activity_duration_ms, 72_000);
    }

    #[test]
    fn legacy_load_and_delete_work_without_activity_sidecar() {
        let (_data, store, state) = fixture();
        let metadata = store.create_turn("question", "answer").unwrap();

        assert!(load_impl(&metadata.id.to_string(), &state)
            .unwrap()
            .activities
            .is_empty());
        assert_eq!(
            delete_impl(&metadata.id.to_string(), &state).unwrap().id,
            metadata.id.to_string()
        );
    }

    #[test]
    fn pending_approval_ids_are_single_use_and_time_out_cleanly() {
        let approvals = PendingApprovals::default();
        let receiver = approvals.register("first").unwrap();
        assert!(approvals.register("first").is_err());

        approvals
            .resolve("first", AuthorizationDecision::Allow)
            .unwrap();
        assert_eq!(
            receiver.recv_timeout(Duration::from_millis(10)).unwrap(),
            AuthorizationDecision::Allow
        );
        assert!(approvals
            .resolve("first", AuthorizationDecision::Deny)
            .unwrap_err()
            .contains("unknown or expired"));

        let receiver = approvals.register("timeout").unwrap();
        assert!(approvals
            .wait("timeout", receiver, Duration::from_millis(1))
            .unwrap_err()
            .contains("timed out"));
        assert!(approvals
            .resolve("timeout", AuthorizationDecision::Allow)
            .is_err());

        let receiver = approvals.register("cancelled").unwrap();
        approvals.cancel_all().unwrap();
        assert_eq!(
            receiver.recv_timeout(Duration::from_millis(10)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn permission_mode_updates_only_the_selected_conversation() {
        let (_data, store, state) = fixture();
        let first = store.create_turn("first", "answer").unwrap();
        let second = store.create_turn("second", "answer").unwrap();

        let updated = super::set_permission_mode_impl(
            &first.id.to_string(),
            PermissionMode::Workspace,
            &state,
        )
        .unwrap();

        assert_eq!(updated.permission_mode, Some(PermissionMode::Workspace));
        assert_eq!(
            store.load(&second.id).unwrap().metadata.permission_mode,
            None
        );
    }

    struct EnvironmentRestore(Vec<(&'static str, Option<OsString>)>);

    impl EnvironmentRestore {
        fn clear(names: &[&'static str]) -> Self {
            Self(
                names
                    .iter()
                    .map(|name| {
                        let previous = std::env::var_os(name);
                        std::env::remove_var(name);
                        (*name, previous)
                    })
                    .collect(),
            )
        }
    }

    impl Drop for EnvironmentRestore {
        fn drop(&mut self) {
            for (name, previous) in self.0.drain(..) {
                match previous {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    #[test]
    fn model_list_uses_saved_provider_configuration() {
        let _environment = environment_lock();
        let _restore =
            EnvironmentRestore::clear(&["DEEPSEEK_API_KEY", "DEEPSEEK_BASE_URL", "DEEPSEEK_MODEL"]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET /models HTTP/1.1\r\n"), "{request}");
            let body = r#"{"object":"list","data":[{"id":"deepseek-flash","object":"model","owned_by":"deepseek","name":"DeepSeek Flash","context_window":1048576,"max_output_tokens":393216}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let root = TempDir::new().unwrap();
        let agent_file = root.path().join("atlas.toml");
        std::fs::write(&agent_file, include_str!("../../../agents/atlas.toml")).unwrap();
        let settings_store = SettingsStore::at(root.path().join("settings.json"));
        let mut settings = AtlasSettings::default();
        settings.deepseek.api_key = Some("saved-key".to_string());
        settings.deepseek.base_url = format!("http://{address}");
        settings_store.save(&settings).unwrap();
        let state = DesktopState::with_runtime_paths(
            ConversationStore::at(root.path().join("data")),
            settings_store,
            agent_file,
        );

        let models = tauri::async_runtime::block_on(list_models_in_background(state)).unwrap();

        server.join().unwrap();
        assert_eq!(models[0].id, "deepseek-flash");
        assert_eq!(models[0].name, "DeepSeek Flash");
        let metadata = serde_json::to_value(&models[0]).unwrap();
        assert_eq!(metadata["contextWindow"], 1048576);
        assert_eq!(metadata["maxOutputTokens"], 393216);
    }

    #[test]
    fn model_selection_updates_only_the_saved_model() {
        let _environment = environment_lock();
        let _restore =
            EnvironmentRestore::clear(&["DEEPSEEK_API_KEY", "DEEPSEEK_BASE_URL", "DEEPSEEK_MODEL"]);
        let root = TempDir::new().unwrap();
        let settings_store = SettingsStore::at(root.path().join("settings.json"));
        let mut saved = AtlasSettings::default();
        saved.deepseek.api_key = Some("saved-key".to_string());
        saved.workspace.default_path = Some(root.path().join("stale-workspace"));
        settings_store.save(&saved).unwrap();
        let state = DesktopState::new_with_settings(
            ConversationStore::at(root.path().join("data")),
            settings_store.clone(),
        );

        let view = set_model_impl("deepseek-v4-pro", &state).unwrap();

        let updated = settings_store.load().unwrap();
        assert_eq!(view.model, "deepseek-v4-pro");
        assert_eq!(updated.deepseek.model, "deepseek-v4-pro");
        assert_eq!(updated.deepseek.api_key.as_deref(), Some("saved-key"));
        assert_eq!(updated.workspace.default_path, saved.workspace.default_path);
    }

    #[derive(Clone)]
    struct FakeResponse {
        chunks: Vec<&'static str>,
        error: Option<&'static str>,
    }

    struct FakeAgent {
        responses: Arc<Mutex<VecDeque<FakeResponse>>>,
        histories: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    }

    impl Agent for FakeAgent {
        fn name(&self) -> &str {
            "fake"
        }

        fn system_prompt(&self) -> &str {
            "fake"
        }

        fn process(
            &self,
            _input: &str,
            _history: &[ConversationMessage],
            _tools: &[ToolDefinition],
        ) -> Result<String, String> {
            Err("fake agent requires streaming".to_string())
        }

        fn process_stream(
            &self,
            _input: &str,
            history: &[ConversationMessage],
            _tools: &[ToolDefinition],
            on_delta: &mut dyn FnMut(&str),
        ) -> Result<String, String> {
            self.histories.lock().unwrap().push(history.to_vec());
            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("fake response queue exhausted");
            let mut answer = String::new();
            for chunk in response.chunks {
                on_delta(chunk);
                answer.push_str(chunk);
            }
            if let Some(error) = response.error {
                Err(error.to_string())
            } else {
                Ok(answer)
            }
        }

        fn generate_conversation_title(&self, _first_input: &str) -> Result<String, String> {
            Ok("Desktop title".to_string())
        }
    }

    fn state_with_responses(
        store: ConversationStore,
        responses: Vec<FakeResponse>,
        histories: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    ) -> DesktopState {
        let responses = Arc::new(Mutex::new(responses.into_iter().collect()));
        let runtime_factory = Arc::new(move || {
            Ok(Runtime::new(AgentRegistry::new(vec![Box::new(
                FakeAgent {
                    responses: Arc::clone(&responses),
                    histories: Arc::clone(&histories),
                },
            )])))
        });
        DesktopState::with_runtime_factory(store, 40, runtime_factory)
    }

    fn state_with_responses_and_automatic(
        store: ConversationStore,
        settings_store: SettingsStore,
        automatic: PathBuf,
        responses: Vec<FakeResponse>,
        runtime_workspaces: Arc<Mutex<Vec<PathBuf>>>,
    ) -> DesktopState {
        let responses = Arc::new(Mutex::new(responses.into_iter().collect()));
        DesktopState::with_runtime_factory_settings_and_workspace_resolver(
            store,
            settings_store,
            PathBuf::from("agents/atlas.toml"),
            {
                let runtime_workspaces = Arc::clone(&runtime_workspaces);
                Arc::new(move |workspace, _| {
                    runtime_workspaces
                        .lock()
                        .unwrap()
                        .push(workspace.to_path_buf());
                    Ok(Runtime::new(AgentRegistry::new(vec![Box::new(
                        FakeAgent {
                            responses: Arc::clone(&responses),
                            histories: Arc::new(Mutex::new(Vec::new())),
                        },
                    )])))
                })
            },
            Arc::new(move || Ok(automatic.clone())),
        )
    }

    fn fixture() -> (TempDir, ConversationStore, DesktopState) {
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let state = DesktopState::new(store.clone());
        (data, store, state)
    }

    #[test]
    fn native_steering_discards_a_stale_tool_and_saves_distinct_inputs() {
        use super::{parse_id, AskCallbacks};
        use crate::process_commands::ProcessContext;
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let store = ConversationStore::at(dir.path().join("data"));
        let state = state_with_responses_and_automatic(
            store.clone(),
            SettingsStore::at(dir.path().join("settings.json")),
            workspace.clone(),
            vec![
                FakeResponse {
                    chunks: vec![
                        r#"{"type":"tool_call","tool":"exec_command","args":{"command":"echo old decision > stale.txt"}}"#,
                    ],
                    error: None,
                },
                FakeResponse {
                    chunks: vec![r#"{"type":"final","content":"Updated request handled."}"#],
                    error: None,
                },
            ],
            Arc::new(Mutex::new(Vec::new())),
        );
        let client = state.processes.initialize("main").unwrap();
        let context = ProcessContext {
            conversation_id: None,
            scope_id: None,
        };
        let scope = state.processes.resolve("main", &client, &context).unwrap();
        let context = ProcessContext {
            conversation_id: None,
            scope_id: Some(scope.id().into()),
        };
        let mut request = String::new();
        let mut submitted = false;
        let result = state
            .ask_with_process_scope(
                "Original request",
                None,
                Some(&workspace),
                PermissionMode::FullAccess,
                AskCallbacks {
                    authorizer: &atlas_agentic::permissions::AllowAllAuthorizer,
                    on_delta: &mut |_| Ok(()),
                    on_tool_event: &mut |event| match event {
                        ToolEvent::RequestStarted { request_id } => request = request_id.clone(),
                        ToolEvent::Started { tool, .. } if tool == "exec_command" && !submitted => {
                            submitted = true;
                            crate::chat_input_commands::submit_impl(
                                &state,
                                "main",
                                &client,
                                &context,
                                &request,
                                "steer-1",
                                "Do not create that file",
                            )
                            .unwrap();
                        }
                        _ => {}
                    },
                },
                Some(scope),
            )
            .unwrap();
        assert!(submitted);
        assert!(!workspace.join("stale.txt").exists());
        assert_eq!(result.additional_inputs.len(), 1);
        let saved = store.load(&parse_id(&result.metadata.id).unwrap()).unwrap();
        assert_eq!(
            saved
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Original request",
                "Do not create that file",
                "Updated request handled."
            ]
        );
        assert_eq!(saved.activities[0].assistant_message_index, 2);
    }

    #[test]
    fn native_initial_stop_and_window_teardown_do_not_save_unaccepted_send() {
        use super::AskCallbacks;
        use crate::process_commands::ProcessContext;
        for explicit_stop in [true, false] {
            let dir = TempDir::new().unwrap();
            let workspace = dir.path().join("work");
            std::fs::create_dir(&workspace).unwrap();
            let store = ConversationStore::at(dir.path().join("data"));
            let state = state_with_responses_and_automatic(
                store.clone(),
                SettingsStore::at(dir.path().join("settings.json")),
                workspace.clone(),
                vec![FakeResponse {
                    chunks: vec![r#"{"type":"final","content":"visible"#, r#" late"}"#],
                    error: None,
                }],
                Arc::new(Mutex::new(Vec::new())),
            );
            let client = state.processes.initialize("main").unwrap();
            let scope = state
                .processes
                .resolve(
                    "main",
                    &client,
                    &ProcessContext {
                        conversation_id: None,
                        scope_id: None,
                    },
                )
                .unwrap();
            let context = ProcessContext {
                conversation_id: None,
                scope_id: Some(scope.id().into()),
            };
            let request = std::cell::RefCell::new(String::new());
            let mut displayed = String::new();
            let mut stopped = false;
            let result = state.ask_with_process_scope(
                "Write something",
                None,
                Some(&workspace),
                PermissionMode::FullAccess,
                AskCallbacks {
                    authorizer: &atlas_agentic::permissions::AllowAllAuthorizer,
                    on_delta: &mut |delta| {
                        displayed.push_str(delta);
                        if !stopped {
                            stopped = true;
                            if explicit_stop {
                                crate::chat_input_commands::stop_impl(
                                    &state,
                                    "main",
                                    &client,
                                    &context,
                                    &request.borrow(),
                                )
                                .unwrap();
                            } else {
                                state.processes.initialize("main").unwrap();
                            }
                        }
                        Ok(())
                    },
                    on_tool_event: &mut |event| {
                        if let ToolEvent::RequestStarted { request_id } = event {
                            request.replace(request_id.clone());
                        }
                    },
                },
                Some(scope),
            );
            assert_eq!(displayed, "visible");
            assert!(result.is_err());
            assert!(store.list().unwrap().is_empty());
        }
    }

    #[test]
    fn pending_desktop_approval_is_withdrawn_on_stop_or_new_input() {
        use super::{DesktopAuthorizer, PendingApprovals};
        use tauri::ipc::Channel;
        for stop in [false, true] {
            let turns = atlas_agentic::turns::TurnManager::default();
            let lease = turns.begin("owner").unwrap();
            if stop {
                turns.cancel("owner", lease.control().request_id()).unwrap();
            } else {
                turns
                    .submit(
                        "owner",
                        lease.control().request_id(),
                        "update",
                        "new direction",
                    )
                    .unwrap();
            }
            let approvals = Arc::new(PendingApprovals::default());
            let authorizer = DesktopAuthorizer {
                turn_owner: Some((turns, "owner".into())),
                approvals: approvals.clone(),
                channel: Channel::new(|_| Ok(())),
            };
            let request = AuthorizationRequest::new("exec_command", "{}".into(), ToolRisk::Command);
            assert!(authorizer.authorize(&request).is_err());
            assert!(approvals.senders.lock().unwrap().is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn desktop_background_survives_saved_turns_and_delete_owns_cleanup() {
        use super::{parse_id, AskCallbacks};
        use crate::process_commands::ProcessContext;
        let root = TempDir::new().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let state = state_with_responses_and_automatic(
            store.clone(),
            SettingsStore::at(root.path().join("config/settings.json")),
            workspace.clone(),
            vec![
                FakeResponse {
                    chunks: vec![
                        r#"{"type":"tool_call","tool":"exec_command","args":{"command":"printf ready; sleep 20","lifetime":"background","yield_time_ms":50}}"#,
                    ],
                    error: None,
                },
                FakeResponse {
                    chunks: vec![r#"{"type":"final","content":"Server ready."}"#],
                    error: None,
                },
                FakeResponse {
                    chunks: vec![r#"{"type":"tool_call","tool":"list_processes","args":{}}"#],
                    error: None,
                },
                FakeResponse {
                    chunks: vec![r#"{"type":"final","content":"Same server."}"#],
                    error: None,
                },
            ],
            seen.clone(),
        );
        let client = state.processes.initialize("main").unwrap();
        let scope = state
            .processes
            .resolve(
                "main",
                &client,
                &ProcessContext {
                    conversation_id: None,
                    scope_id: None,
                },
            )
            .unwrap();
        let first = state
            .ask_with_process_scope(
                "Start background",
                None,
                Some(&workspace),
                PermissionMode::FullAccess,
                AskCallbacks {
                    authorizer: &atlas_agentic::permissions::AllowAllAuthorizer,
                    on_delta: &mut |_| Ok(()),
                    on_tool_event: &mut |_| {},
                },
                Some(scope.clone()),
            )
            .unwrap();
        let id = parse_id(&first.metadata.id).unwrap();
        let original = scope.list().unwrap()[0].session_id.clone();
        assert!(scope.list().unwrap()[0].running);
        let restored = state
            .processes
            .resolve(
                "main",
                &client,
                &ProcessContext {
                    conversation_id: Some(id.clone()),
                    scope_id: Some("untrusted-other-scope".into()),
                },
            )
            .unwrap();
        assert_eq!(restored.id(), scope.id());
        let next = state
            .ask_with_process_scope(
                "Inspect existing",
                Some(&id),
                Some(Path::new("/not-the-saved-workspace")),
                PermissionMode::FullAccess,
                AskCallbacks {
                    authorizer: &atlas_agentic::permissions::AllowAllAuthorizer,
                    on_delta: &mut |_| Ok(()),
                    on_tool_event: &mut |_| {},
                },
                Some(restored),
            )
            .unwrap();
        assert!(!next.created);
        assert_eq!(scope.list().unwrap()[0].session_id, original);
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            [workspace.clone(), workspace]
        );
        assert_eq!(store.load(&id).unwrap().messages.len(), 4);
        delete_impl(&first.metadata.id, &state).unwrap();
        assert!(scope.list().is_err());
        assert!(store.list().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn process_tools_obey_saved_permissions_and_ignore_frontend_escalation() {
        use super::AskCallbacks;
        use crate::process_commands::ProcessContext;
        struct Deny(std::cell::Cell<usize>);
        impl atlas_agentic::permissions::ToolAuthorizer for Deny {
            fn authorize(
                &self,
                _: &atlas_agentic::permissions::AuthorizationRequest,
            ) -> Result<atlas_agentic::permissions::AuthorizationDecision, String> {
                self.0.set(self.0.get() + 1);
                Ok(atlas_agentic::permissions::AuthorizationDecision::Deny)
            }
        }
        let root = TempDir::new().unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let saved = store
            .create_turn_with_workspace("before", "answer", Some(root.path()))
            .unwrap();
        store
            .set_permission_mode(&saved.id, PermissionMode::Ask)
            .unwrap();
        let state = state_with_responses_and_automatic(
            store,
            SettingsStore::at(root.path().join("config/settings.json")),
            root.path().to_path_buf(),
            vec![
                FakeResponse {
                    chunks: vec![
                        r#"{"type":"tool_call","tool":"exec_command","args":{"command":"touch forbidden","lifetime":"background","yield_time_ms":0}}"#,
                    ],
                    error: None,
                },
                FakeResponse {
                    chunks: vec![r#"{"type":"final","content":"Request denied."}"#],
                    error: None,
                },
            ],
            Arc::new(Mutex::new(Vec::new())),
        );
        let client = state.processes.initialize("main").unwrap();
        let scope = state
            .processes
            .resolve(
                "main",
                &client,
                &ProcessContext {
                    conversation_id: Some(saved.id.clone()),
                    scope_id: None,
                },
            )
            .unwrap();
        let deny = Deny(std::cell::Cell::new(0));
        state
            .ask_with_process_scope(
                "launch",
                Some(&saved.id),
                Some(Path::new("/wrong")),
                PermissionMode::FullAccess,
                AskCallbacks {
                    authorizer: &deny,
                    on_delta: &mut |_| Ok(()),
                    on_tool_event: &mut |_| {},
                },
                Some(scope.clone()),
            )
            .unwrap();
        assert_eq!(deny.0.get(), 1);
        assert!(scope.list().unwrap().is_empty());
        assert!(!root.path().join("forbidden").exists());
    }

    #[cfg(unix)]
    #[test]
    fn accepted_failed_background_work_keeps_its_saved_session_owner() {
        use super::AskCallbacks;
        use crate::process_commands::ProcessContext;
        let root = TempDir::new().unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let state = state_with_responses_and_automatic(
            store.clone(),
            SettingsStore::at(root.path().join("config/settings.json")),
            root.path().to_path_buf(),
            vec![
                FakeResponse {
                    chunks: vec![
                        r#"{"type":"tool_call","tool":"exec_command","args":{"command":"sleep 20","lifetime":"background","yield_time_ms":0}}"#,
                    ],
                    error: None,
                },
                FakeResponse {
                    chunks: vec![],
                    error: Some("fake provider failure"),
                },
            ],
            Arc::new(Mutex::new(Vec::new())),
        );
        let client = state.processes.initialize("main").unwrap();
        let scope = state
            .processes
            .resolve(
                "main",
                &client,
                &ProcessContext {
                    conversation_id: None,
                    scope_id: None,
                },
            )
            .unwrap();
        let result = state.ask_with_process_scope(
            "Start service",
            None,
            Some(root.path()),
            PermissionMode::FullAccess,
            AskCallbacks {
                authorizer: &atlas_agentic::permissions::AllowAllAuthorizer,
                on_delta: &mut |_| Ok(()),
                on_tool_event: &mut |_| {},
            },
            Some(scope.clone()),
        );
        let result = result.unwrap();
        assert!(result.failure.is_some());
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(scope.list().unwrap()[0].running);
        state.processes.initialize("main").unwrap();
        assert!(scope.list().unwrap()[0].running);
        super::delete_impl(&result.metadata.id, &state).unwrap();
        assert!(scope.list().is_err());
    }

    #[test]
    fn crud_does_not_need_provider_configuration() {
        let (_data, store, state) = fixture();
        let saved = store.create_turn("question", "answer").unwrap();

        let listed = list_impl(&state).unwrap();
        let loaded = load_impl(&saved.id.to_string(), &state).unwrap();
        let renamed = rename_impl(&saved.id.to_string(), "New title", &state).unwrap();

        assert_eq!(listed.len(), 1);
        assert_eq!(loaded.metadata.id, saved.id.to_string());
        assert_eq!(renamed.title, "New title");
    }

    #[test]
    fn list_returns_most_recent_first() {
        let (_data, store, state) = fixture();
        let older = store.create_turn("older", "answer").unwrap();
        let newer = store.create_turn("newer", "answer").unwrap();

        let listed = list_impl(&state).unwrap();

        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, newer.id.to_string());
        assert_eq!(listed[1].id, older.id.to_string());
    }

    #[test]
    fn load_rejects_invalid_id() {
        let (_data, _store, state) = fixture();

        let error = load_impl("not-an-id", &state).unwrap_err();

        assert!(error.contains("invalid conversation ID"), "{error}");
    }

    #[test]
    fn rename_returns_updated_metadata_and_preserves_history() {
        let (_data, store, state) = fixture();
        let saved = store.create_turn("question", "answer").unwrap();

        let renamed = rename_impl(&saved.id.to_string(), "  Desktop work  ", &state).unwrap();
        let loaded = store.load(&saved.id).unwrap();

        assert_eq!(renamed.title, "Desktop work");
        assert_eq!(loaded.metadata.title, "Desktop work");
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[0].content, "question");
        assert_eq!(loaded.messages[1].content, "answer");
    }

    #[test]
    fn delete_returns_id_and_removes_conversation() {
        let (_data, store, state) = fixture();
        let saved = store.create_turn("question", "answer").unwrap();

        let deleted = delete_impl(&saved.id.to_string(), &state).unwrap();

        assert_eq!(deleted.id, saved.id.to_string());
        assert!(store.list().unwrap().is_empty());
        assert!(store.load(&saved.id).is_err());
    }

    #[test]
    fn ask_forwards_deltas_in_order_and_returns_metadata() {
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let histories = Arc::new(Mutex::new(Vec::new()));
        let state = state_with_responses(
            store.clone(),
            vec![FakeResponse {
                chunks: vec!["Hello", " ", "desktop"],
                error: None,
            }],
            histories,
        );
        let mut deltas = Vec::new();

        let result = state
            .ask_with_sink("hello", None, Some(data.path()), &mut |delta| {
                deltas.push(delta.to_string())
            })
            .unwrap();

        assert_eq!(deltas, vec!["Hello", " ", "desktop"]);
        assert_eq!(result.answer, "Hello desktop");
        assert!(result.created);
        assert_eq!(result.metadata.title, "Desktop title");
        assert!(result
            .activities
            .iter()
            .any(|activity| activity.summary == "Thinking"));
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn mcp_inspection_uses_saved_authority_without_changing_history() {
        let root = TempDir::new().unwrap();
        let workspace = root.path().join("saved");
        let requested = root.path().join("requested");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&requested).unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let saved = store
            .create_turn_with_workspace("question", "answer", Some(&workspace))
            .unwrap();
        store
            .set_permission_mode(&saved.id, PermissionMode::Ask)
            .unwrap();
        let state = state_with_responses_and_automatic(
            store.clone(),
            SettingsStore::at(root.path().join("config/settings.json")),
            requested.clone(),
            vec![],
            Arc::new(Mutex::new(Vec::new())),
        );
        assert_eq!(
            state
                .mcp_inspection_context(
                    Some(&saved.id),
                    Some(&requested),
                    PermissionMode::FullAccess
                )
                .unwrap(),
            (workspace.canonicalize().unwrap(), PermissionMode::Ask)
        );
        assert_eq!(
            state
                .mcp_inspection_context(None, Some(&requested), PermissionMode::Workspace)
                .unwrap(),
            (requested.canonicalize().unwrap(), PermissionMode::Workspace)
        );
        assert_eq!(store.load(&saved.id).unwrap().messages.len(), 2);
    }

    #[test]
    fn skill_creation_uses_saved_workspace_and_keeps_conversation_history_unchanged() {
        let root = TempDir::new().unwrap();
        let saved_workspace = root.path().join("saved");
        let requested = root.path().join("requested");
        std::fs::create_dir_all(&saved_workspace).unwrap();
        std::fs::create_dir_all(&requested).unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let saved = store
            .create_turn_with_workspace("question", "answer", Some(&saved_workspace))
            .unwrap();
        let state = state_with_responses_and_automatic(
            store.clone(),
            SettingsStore::at(root.path().join("config/settings.json")),
            requested.clone(),
            vec![],
            Arc::new(Mutex::new(Vec::new())),
        );
        let skills = state
            .skills_store(Some(&saved.id), Some(&requested))
            .unwrap();
        let input = atlas_agentic::skills::SkillDraftInput {
            name: "review".into(),
            title: None,
            description: "Review changes".into(),
            instructions: "Inspect context first.".into(),
            files: None,
        };
        let skill = skills
            .create(input, atlas_agentic::skills::SkillScope::Project)
            .unwrap();
        assert_eq!(skill.id, "project:review");
        assert!(skill.source.is_none());
        assert!(saved_workspace
            .join(".agents/skills/review/SKILL.md")
            .is_file());
        assert!(!requested.join(".agents").exists());
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.load(&saved.id).unwrap().messages.len(), 2);
    }

    #[test]
    fn skills_use_saved_workspace_and_settings_directory_without_model_setup() {
        let root = TempDir::new().unwrap();
        let saved_workspace = root.path().join("saved");
        let requested = root.path().join("requested");
        let config = root.path().join("config");
        for path in [&saved_workspace, &requested, &config] {
            std::fs::create_dir_all(path).unwrap();
        }
        for (base, name) in [
            (saved_workspace.join(".agents/skills"), "saved-skill"),
            (requested.join(".agents/skills"), "wrong-skill"),
            (config.join("skills"), "personal-skill"),
        ] {
            let folder = base.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("SKILL.md"),
                format!(
                    "---\nname: {name}\ndescription: Test instructions\n---\nRead context first."
                ),
            )
            .unwrap();
        }
        let store = ConversationStore::at(root.path().join("data"));
        let saved = store
            .create_turn_with_workspace("question", "answer", Some(&saved_workspace))
            .unwrap();
        let state = state_with_responses_and_automatic(
            store,
            SettingsStore::at(config.join("settings.json")),
            requested.clone(),
            vec![],
            Arc::new(Mutex::new(Vec::new())),
        );
        let catalog = state
            .skills_store(Some(&saved.id), Some(&requested))
            .unwrap()
            .list()
            .unwrap();
        let ids = catalog
            .skills
            .iter()
            .map(|skill| skill.id.as_str())
            .collect::<Vec<_>>();
        assert!(ids.contains(&"project:saved-skill"));
        assert!(ids.contains(&"personal:personal-skill"));
        assert!(!ids.contains(&"project:wrong-skill"));
        assert!(!root.path().join("config/settings.json").exists());
    }

    #[test]
    fn automatic_workspace_is_the_fallback_for_new_and_legacy_conversations() {
        let root = TempDir::new().unwrap();
        let automatic = root.path().join("Atlas");
        std::fs::create_dir(&automatic).unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let settings_store = SettingsStore::at(root.path().join("settings.json"));
        let legacy = store.create_turn("old question", "old answer").unwrap();
        let state = state_with_responses_and_automatic(
            store.clone(),
            settings_store,
            automatic.clone(),
            vec![],
            Arc::new(Mutex::new(Vec::new())),
        );
        let effective = AtlasSettings::default().resolve_with(|_| None).unwrap();

        assert_eq!(
            state.resolve_workspace(None, None, &effective).unwrap(),
            automatic.canonicalize().unwrap()
        );
        assert_eq!(
            state
                .resolve_workspace(Some(&legacy.id), None, &effective)
                .unwrap(),
            automatic.canonicalize().unwrap()
        );
    }

    #[test]
    fn requested_configured_and_saved_workspaces_follow_authority_order() {
        let root = TempDir::new().unwrap();
        let automatic = root.path().join("Atlas");
        let configured = root.path().join("configured");
        let requested = root.path().join("requested");
        let saved_workspace = root.path().join("saved");
        for path in [&automatic, &configured, &requested, &saved_workspace] {
            std::fs::create_dir(path).unwrap();
        }
        let store = ConversationStore::at(root.path().join("data"));
        let saved = store
            .create_turn_with_workspace("old question", "old answer", Some(&saved_workspace))
            .unwrap();
        let settings_store = SettingsStore::at(root.path().join("settings.json"));
        let state = state_with_responses_and_automatic(
            store,
            settings_store,
            automatic,
            vec![],
            Arc::new(Mutex::new(Vec::new())),
        );
        let mut settings = AtlasSettings::default();
        settings.workspace.default_path = Some(configured.clone());
        let effective = settings.resolve_with(|_| None).unwrap();

        assert_eq!(
            state
                .resolve_workspace(None, Some(&requested), &effective)
                .unwrap(),
            requested.canonicalize().unwrap()
        );
        assert_eq!(
            state.resolve_workspace(None, None, &effective).unwrap(),
            configured.canonicalize().unwrap()
        );
        assert_eq!(
            state
                .resolve_workspace(Some(&saved.id), Some(&requested), &effective)
                .unwrap(),
            saved_workspace.canonicalize().unwrap()
        );
    }

    #[test]
    fn successful_legacy_ask_uses_and_assigns_the_automatic_workspace() {
        let root = TempDir::new().unwrap();
        let automatic = root.path().join("Atlas");
        std::fs::create_dir(&automatic).unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let legacy = store.create_turn("old question", "old answer").unwrap();
        let runtime_workspaces = Arc::new(Mutex::new(Vec::new()));
        let state = state_with_responses_and_automatic(
            store.clone(),
            SettingsStore::at(root.path().join("settings.json")),
            automatic.clone(),
            vec![FakeResponse {
                chunks: vec!["next answer"],
                error: None,
            }],
            Arc::clone(&runtime_workspaces),
        );

        let result = state
            .ask_with_sink("next question", Some(&legacy.id), None, &mut |_| {})
            .unwrap();

        let expected = automatic.canonicalize().unwrap();
        assert_eq!(
            result.metadata.workspace.unwrap().path,
            expected.display().to_string()
        );
        assert_eq!(*runtime_workspaces.lock().unwrap(), vec![expected.clone()]);
        assert_eq!(
            store.load(&legacy.id).unwrap().metadata.workspace_path,
            Some(expected)
        );
    }

    #[test]
    fn automatic_settings_view_is_marked_and_configured_default_stays_explicit() {
        let root = TempDir::new().unwrap();
        let automatic = root.path().join("Atlas");
        let configured = root.path().join("configured");
        std::fs::create_dir(&automatic).unwrap();
        std::fs::create_dir(&configured).unwrap();
        let settings_store = SettingsStore::at(root.path().join("settings.json"));
        let state = state_with_responses_and_automatic(
            ConversationStore::at(root.path().join("data")),
            settings_store.clone(),
            automatic.clone(),
            vec![],
            Arc::new(Mutex::new(Vec::new())),
        );

        let automatic_view = load_settings_impl(&state).unwrap();
        assert!(automatic_view.default_workspace_automatic);
        assert_eq!(automatic_view.default_workspace_error, None);
        assert_eq!(
            automatic_view.default_workspace.unwrap().path,
            automatic.canonicalize().unwrap().display().to_string()
        );

        let mut settings = AtlasSettings::default();
        settings.workspace.default_path = Some(configured.clone());
        settings_store.save(&settings).unwrap();
        let configured_view = load_settings_impl(&state).unwrap();
        assert!(!configured_view.default_workspace_automatic);
        assert_eq!(configured_view.default_workspace_error, None);
        assert_eq!(
            configured_view.default_workspace.unwrap().path,
            configured.canonicalize().unwrap().display().to_string()
        );
    }

    #[test]
    fn settings_remain_editable_when_the_configured_default_is_stale() {
        let root = TempDir::new().unwrap();
        let stale = root.path().join("deleted-default");
        let settings_store = SettingsStore::at(root.path().join("settings.json"));
        let mut settings = AtlasSettings::default();
        settings.workspace.default_path = Some(stale.clone());
        settings_store.save(&settings).unwrap();
        let automatic_calls = Arc::new(AtomicUsize::new(0));
        let state = DesktopState::with_runtime_factory_settings_and_workspace_resolver(
            ConversationStore::at(root.path().join("data")),
            settings_store,
            PathBuf::from("agents/atlas.toml"),
            Arc::new(|_, _| Err("runtime must not be built".to_string())),
            {
                let automatic_calls = Arc::clone(&automatic_calls);
                Arc::new(move || {
                    automatic_calls.fetch_add(1, Ordering::SeqCst);
                    Err("automatic resolver must not run".to_string())
                })
            },
        );

        let view = load_settings_impl(&state).unwrap();

        assert!(!view.default_workspace_automatic);
        assert_eq!(
            view.default_workspace.unwrap().path,
            stale.display().to_string()
        );
        assert!(view.default_workspace_error.unwrap().contains("workspace"));
        assert_eq!(automatic_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn settings_remain_editable_when_the_automatic_workspace_is_unavailable() {
        let root = TempDir::new().unwrap();
        let state = DesktopState::with_runtime_factory_settings_and_workspace_resolver(
            ConversationStore::at(root.path().join("data")),
            SettingsStore::at(root.path().join("settings.json")),
            PathBuf::from("agents/atlas.toml"),
            Arc::new(|_, _| Err("runtime must not be built".to_string())),
            Arc::new(|| Err("could not resolve the user home directory".to_string())),
        );

        let view = load_settings_impl(&state).unwrap();

        assert!(view.default_workspace_automatic);
        assert_eq!(view.default_workspace, None);
        assert_eq!(
            view.default_workspace_error.as_deref(),
            Some("could not resolve the user home directory")
        );
    }

    #[test]
    fn first_ask_failure_leaves_store_empty() {
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let histories = Arc::new(Mutex::new(Vec::new()));
        let state = state_with_responses(
            store.clone(),
            vec![FakeResponse {
                chunks: vec!["partial"],
                error: Some("model failed"),
            }],
            histories,
        );
        let mut deltas = Vec::new();

        let error = state
            .ask_with_sink("hello", None, Some(data.path()), &mut |delta| {
                deltas.push(delta.to_string())
            })
            .unwrap_err();

        assert_eq!(error, "model failed");
        assert_eq!(deltas, vec!["partial"]);
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn continuing_ask_passes_history_and_keeps_id() {
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let saved = store
            .create_turn_with_workspace("first question", "first answer", Some(data.path()))
            .unwrap();
        let histories = Arc::new(Mutex::new(Vec::new()));
        let state = state_with_responses(
            store.clone(),
            vec![FakeResponse {
                chunks: vec!["next answer"],
                error: None,
            }],
            Arc::clone(&histories),
        );

        let result = state
            .ask_with_sink(
                "next question",
                Some(&saved.id),
                Some(Path::new("/frontend/must/be/ignored")),
                &mut |_| {},
            )
            .unwrap();

        assert_eq!(result.metadata.id, saved.id.to_string());
        assert!(!result.created);
        let captured = histories.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].len(), 2);
        assert_eq!(captured[0][0].content, "first question");
        assert_eq!(captured[0][1].content, "first answer");
        assert_eq!(store.load(&saved.id).unwrap().messages.len(), 4);
    }

    #[test]
    fn provider_failure_does_not_damage_history() {
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let saved = store
            .create_turn_with_workspace("first question", "first answer", Some(data.path()))
            .unwrap();
        let state = DesktopState::with_runtime_factory(
            store.clone(),
            40,
            Arc::new(|| Err("provider is not configured".to_string())),
        );

        let error = state
            .ask_with_sink("next question", Some(&saved.id), None, &mut |_| {})
            .unwrap_err();

        assert_eq!(error, "provider is not configured");
        let loaded = store.load(&saved.id).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.metadata.message_count, 2);
    }

    #[test]
    fn legacy_provider_failure_preserves_unassigned_metadata() {
        let root = TempDir::new().unwrap();
        let automatic = root.path().join("Atlas");
        std::fs::create_dir(&automatic).unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let legacy = store.create_turn("old question", "old answer").unwrap();
        let before = store.load(&legacy.id).unwrap();
        let state = DesktopState::with_runtime_factory_settings_and_workspace_resolver(
            store.clone(),
            SettingsStore::at(root.path().join("settings.json")),
            PathBuf::from("agents/atlas.toml"),
            Arc::new(|_, _| Err("provider is not configured".to_string())),
            Arc::new(move || Ok(automatic.clone())),
        );

        let error = state
            .ask_with_sink("next question", Some(&legacy.id), None, &mut |_| {})
            .unwrap_err();

        assert_eq!(error, "provider is not configured");
        assert_eq!(store.load(&legacy.id).unwrap(), before);
    }

    #[test]
    fn legacy_sink_failure_preserves_unassigned_metadata() {
        let root = TempDir::new().unwrap();
        let automatic = root.path().join("Atlas");
        std::fs::create_dir(&automatic).unwrap();
        let store = ConversationStore::at(root.path().join("data"));
        let legacy = store.create_turn("old question", "old answer").unwrap();
        let before = store.load(&legacy.id).unwrap();
        let state = state_with_responses_and_automatic(
            store.clone(),
            SettingsStore::at(root.path().join("settings.json")),
            automatic,
            vec![FakeResponse {
                chunks: vec!["next answer"],
                error: None,
            }],
            Arc::new(Mutex::new(Vec::new())),
        );

        let error = state
            .ask_with_workspace_and_fallible_sink(
                "next question",
                Some(&legacy.id),
                None,
                &mut |_| Err("stream receiver closed".to_string()),
            )
            .unwrap_err();

        assert_eq!(error, "stream receiver closed");
        assert_eq!(store.load(&legacy.id).unwrap(), before);
    }

    #[test]
    fn configured_ask_constructs_the_blocking_provider_off_the_async_executor() {
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let runtime_factory = Arc::new(|| {
            let definition = LocalAgentDefinition::from_toml(
                r#"
name = "atlas"
display_name = "Atlas"
model_provider = "deepseek"
model = "deepseek-flash"
system_prompt = "You are Atlas."
conversation_title_prompt = "Return a short title."
"#,
            )?;
            let provider = Box::new(DeepSeekProvider::new(DeepSeekConfig {
                api_key: "test-key".to_string(),
                base_url: "http://127.0.0.1:9".to_string(),
                model: "deepseek-flash".to_string(),
            }));
            Ok(Runtime::new(AgentRegistry::new(vec![Box::new(
                LocalAgent::new(definition, provider),
            )])))
        });
        let state = DesktopState::with_runtime_factory(store.clone(), 40, runtime_factory);

        let error = tauri::async_runtime::block_on(ask_in_background(
            "hello".to_string(),
            None,
            Some(data.path().display().to_string()),
            PermissionMode::Ask,
            state,
            DesktopAskCallbacks {
                authorizer: atlas_agentic::permissions::AllowAllAuthorizer,
                on_delta: |_: &str| Ok(()),
                on_tool_event: |_: &ToolEvent| {},
            },
        ))
        .unwrap_err();

        assert!(error.contains("DeepSeek stream request failed"), "{error}");
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn settings_view_reports_credential_source_without_exposing_the_key() {
        let _guard = environment_lock();
        let previous = std::env::var_os("DEEPSEEK_API_KEY");
        std::env::remove_var("DEEPSEEK_API_KEY");
        let data = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let settings_store = SettingsStore::at(config.path().join("settings.json"));
        let mut saved = AtlasSettings::default();
        saved.deepseek.api_key = Some("saved-secret".to_string());
        settings_store.save(&saved).unwrap();
        let state = DesktopState::new_with_settings(store, settings_store);

        let view = load_settings_impl(&state).unwrap();
        let json = serde_json::to_string(&view).unwrap();
        if let Some(value) = previous {
            std::env::set_var("DEEPSEEK_API_KEY", value);
        }

        assert_eq!(view.api_key_source, "settings");
        assert!(!json.contains("saved-secret"), "{json}");
    }

    #[test]
    fn settings_view_distinguishes_missing_settings_and_environment_sources() {
        let missing = AtlasSettings::default();
        assert_eq!(
            settings_view(
                &missing,
                missing.resolve_with(|_| None).unwrap(),
                Some(super::workspace_dto(Path::new("/tmp/Atlas"))),
                true,
                None,
            )
            .api_key_source,
            "missing"
        );

        let mut saved = AtlasSettings::default();
        saved.deepseek.api_key = Some("saved-secret".to_string());
        assert_eq!(
            settings_view(
                &saved,
                saved.resolve_with(|_| None).unwrap(),
                Some(super::workspace_dto(Path::new("/tmp/Atlas"))),
                true,
                None,
            )
            .api_key_source,
            "settings"
        );

        let environment = saved
            .resolve_with(|name| {
                (name == "DEEPSEEK_API_KEY").then(|| OsString::from("environment-secret"))
            })
            .unwrap();
        let view = settings_view(
            &saved,
            environment,
            Some(super::workspace_dto(Path::new("/tmp/Atlas"))),
            true,
            None,
        );
        let json = serde_json::to_string(&view).unwrap();
        assert_eq!(view.api_key_source, "environment");
        assert_eq!(view.environment_overrides, vec!["apiKey"]);
        assert!(!json.contains("saved-secret"), "{json}");
        assert!(!json.contains("environment-secret"), "{json}");
    }

    #[test]
    fn settings_view_keeps_saved_values_editable_when_environment_overrides_runtime() {
        let mut saved = AtlasSettings::default();
        saved.deepseek.base_url = "https://saved.example.test".to_string();
        saved.deepseek.model = "saved-model".to_string();
        saved.conversation.history_limit = 17;
        let effective = saved
            .resolve_with(|name| match name {
                "DEEPSEEK_BASE_URL" => Some(OsString::from("https://environment.example.test")),
                "DEEPSEEK_MODEL" => Some(OsString::from("environment-model")),
                "ATLAS_HISTORY_MESSAGES" => Some(OsString::from("9")),
                _ => None,
            })
            .unwrap();

        let view = settings_view(
            &saved,
            effective,
            Some(super::workspace_dto(Path::new("/tmp/Atlas"))),
            true,
            None,
        );

        assert_eq!(view.base_url, "https://saved.example.test");
        assert_eq!(view.model, "saved-model");
        assert_eq!(view.active_model, "environment-model");
        assert_eq!(view.history_limit, 17);
        assert_eq!(
            view.environment_overrides,
            vec!["baseUrl", "model", "historyLimit"]
        );
    }

    #[test]
    fn settings_and_model_updates_use_the_agent_provider_fallback() {
        let config = TempDir::new().unwrap();
        let agent = config.path().join("agent.toml");
        std::fs::write(&agent,"name='test'\ndisplay_name='Test'\nmodel_provider='openai'\nmodel='alias'\nsystem_prompt='System'\nconversation_title_prompt='Title'\n").unwrap();
        let mut state = DesktopState::new_with_settings(
            ConversationStore::at(config.path().join("data")),
            SettingsStore::at(config.path().join("settings.json")),
        );
        state.agent_file = agent;
        let view = load_settings_impl(&state).unwrap();
        assert_eq!(view.provider, atlas_agentic::settings::ProviderId::Openai);
        assert_eq!(view.active_model, "alias");
        let updated =
            super::set_model_for_source("manual-alias", view.source.as_ref(), &state).unwrap();
        assert_eq!(
            updated.provider,
            atlas_agentic::settings::ProviderId::Openai
        );
        assert_eq!(updated.active_model, "manual-alias");
    }

    #[test]
    fn provider_profile_save_is_isolated_and_view_never_exposes_keys() {
        let config = TempDir::new().unwrap();
        let settings_store = SettingsStore::at(config.path().join("settings.json"));
        let mut saved = AtlasSettings::default();
        saved.deepseek.api_key = Some("keep-deepseek".into());
        settings_store.save(&saved).unwrap();
        let state = DesktopState::new_with_settings(
            ConversationStore::at(config.path().join("data")),
            settings_store.clone(),
        );
        let input: SaveSettingsInput = serde_json::from_value(serde_json::json!({
            "apiKey":null,"clearApiKey":false,"baseUrl":"https://api.deepseek.com","model":"deepseek-flash","historyLimit":40,"defaultWorkspacePath":null,"defaultPermissionMode":"ask",
            "selectedProvider":"openai", "profilePatches":[{"provider":"openai","apiKey":"private-openai","clearApiKey":false,"baseUrl":"https://example.test/v1","model":"alias"}]
        })).unwrap();
        let view = save_settings_impl(input, &state).unwrap();
        let serialized = serde_json::to_value(&view).unwrap();
        assert_eq!(serialized["provider"], "openai");
        assert!(!serialized.to_string().contains("private-openai"));
        assert!(!serialized.to_string().contains("keep-deepseek"));
        let loaded = settings_store.load().unwrap();
        assert_eq!(loaded.deepseek.api_key.as_deref(), Some("keep-deepseek"));
        assert_eq!(
            loaded.resolve_with(|_| None).unwrap().api_key.as_deref(),
            Some("private-openai")
        );
    }

    #[test]
    fn blank_api_key_input_preserves_saved_key_and_clear_removes_only_it() {
        let data = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let settings_store = SettingsStore::at(config.path().join("settings.json"));
        let mut saved = AtlasSettings::default();
        saved.deepseek.api_key = Some("saved-secret".to_string());
        saved.deepseek.model = "saved-model".to_string();
        settings_store.save(&saved).unwrap();
        let state = DesktopState::new_with_settings(store, settings_store.clone());
        let input = SaveSettingsInput {
            selected_provider: None,
            profile_patches: Vec::new(),
            model_limits: None,
            api_key: None,
            clear_api_key: false,
            base_url: saved.deepseek.base_url.clone(),
            model: saved.deepseek.model.clone(),
            history_limit: saved.conversation.history_limit,
            default_workspace_path: None,
            default_permission_mode: PermissionMode::Ask,
            compaction: None,
            process_limits: None,
        };

        save_settings_impl(input.clone(), &state).unwrap();
        assert_eq!(
            settings_store.load().unwrap().deepseek.api_key.as_deref(),
            Some("saved-secret")
        );
        save_settings_impl(
            SaveSettingsInput {
                model_limits: None,
                clear_api_key: true,
                ..input
            },
            &state,
        )
        .unwrap();
        let cleared = settings_store.load().unwrap();
        assert_eq!(cleared.deepseek.api_key, None);
        assert_eq!(cleared.deepseek.model, "saved-model");
    }

    #[test]
    fn blank_api_key_input_never_copies_an_environment_key_into_settings() {
        let _guard = environment_lock();
        let previous = std::env::var_os("DEEPSEEK_API_KEY");
        std::env::set_var("DEEPSEEK_API_KEY", "environment-secret");
        let data = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let settings_store = SettingsStore::at(config.path().join("settings.json"));
        let state = DesktopState::new_with_settings(
            ConversationStore::at(data.path().to_path_buf()),
            settings_store.clone(),
        );
        let defaults = AtlasSettings::default();

        let result = save_settings_impl(
            SaveSettingsInput {
                selected_provider: None,
                profile_patches: Vec::new(),
                model_limits: None,
                api_key: None,
                clear_api_key: false,
                base_url: defaults.deepseek.base_url,
                model: defaults.deepseek.model,
                history_limit: defaults.conversation.history_limit,
                default_workspace_path: None,
                default_permission_mode: PermissionMode::Ask,
                compaction: None,
                process_limits: None,
            },
            &state,
        );
        match previous {
            Some(value) => std::env::set_var("DEEPSEEK_API_KEY", value),
            None => std::env::remove_var("DEEPSEEK_API_KEY"),
        }

        assert_eq!(result.unwrap().api_key_source, "environment");
        assert_eq!(settings_store.load().unwrap().deepseek.api_key, None);
    }

    #[test]
    fn workspace_validation_returns_canonical_path_and_name() {
        let workspace = TempDir::new().unwrap();

        let validated = validate_workspace_impl(&workspace.path().display().to_string()).unwrap();

        assert_eq!(
            validated.path,
            workspace
                .path()
                .canonicalize()
                .unwrap()
                .display()
                .to_string()
        );
        assert_eq!(
            validated.name,
            workspace.path().file_name().unwrap().to_string_lossy()
        );
    }

    #[test]
    fn compaction_settings_round_trip_through_native_save_and_load() {
        let data = TempDir::new().unwrap();
        let settings_store = SettingsStore::at(data.path().join("settings.json"));
        let state = DesktopState::new_with_settings(
            ConversationStore::at(data.path().join("history")),
            settings_store,
        );
        let before = load_settings_impl(&state).unwrap();
        let initial = serde_json::json!({
            "apiKey": null, "clearApiKey": false, "baseUrl": before.base_url,
            "model": before.active_model, "historyLimit": 40, "defaultWorkspacePath": null,
            "defaultPermissionMode": "ask",
        });
        let mut edited = initial.clone();
        let mut policy = before.compaction_defaults.clone();
        policy.auto_enabled = true;
        edited["compaction"] = serde_json::json!({"global": {"policy": &policy}});
        let after = save_settings_impl(serde_json::from_value(edited).unwrap(), &state).unwrap();
        assert_eq!(after.compaction.global.as_ref(), Some(&policy));

        save_settings_impl(serde_json::from_value(initial.clone()).unwrap(), &state).unwrap();
        assert_eq!(
            load_settings_impl(&state)
                .unwrap()
                .compaction
                .global
                .as_ref(),
            Some(&policy)
        );

        let mut cleared = initial;
        cleared["compaction"] = serde_json::json!({"global": {"policy": null}});
        let after = save_settings_impl(serde_json::from_value(cleared).unwrap(), &state).unwrap();
        assert!(after.compaction.global.is_none());
    }

    #[test]
    fn invalid_settings_save_preserves_the_previous_file() {
        let data = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let settings_store = SettingsStore::at(config.path().join("settings.json"));
        let saved = AtlasSettings::default();
        settings_store.save(&saved).unwrap();
        let state = DesktopState::new_with_settings(store, settings_store.clone());

        let error = save_settings_impl(
            SaveSettingsInput {
                selected_provider: None,
                profile_patches: Vec::new(),
                model_limits: None,
                api_key: None,
                clear_api_key: false,
                base_url: saved.deepseek.base_url.clone(),
                model: saved.deepseek.model.clone(),
                history_limit: 0,
                default_workspace_path: None,
                default_permission_mode: PermissionMode::Ask,
                compaction: None,
                process_limits: None,
            },
            &state,
        )
        .unwrap_err();

        assert!(error.contains("history"), "{error}");
        assert_eq!(settings_store.load().unwrap(), saved);
    }

    #[test]
    fn workspace_assignment_returns_workspace_aware_metadata() {
        let data = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().to_path_buf());
        let saved = store.create_turn("question", "answer").unwrap();
        let state = DesktopState::new(store);

        let assigned = super::assign_workspace_impl(
            &saved.id.to_string(),
            &workspace.path().display().to_string(),
            &state,
        )
        .unwrap();

        assert_eq!(
            assigned.workspace.unwrap().path,
            workspace
                .path()
                .canonicalize()
                .unwrap()
                .display()
                .to_string()
        );
    }

    #[test]
    fn deleted_saved_workspace_fails_before_runtime_and_history_mutation() {
        let data = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let workspace_path = workspace.path().to_path_buf();
        let store = ConversationStore::at(data.path().to_path_buf());
        let saved = store
            .create_turn_with_workspace("question", "answer", Some(&workspace_path))
            .unwrap();
        let before = store.load(&saved.id).unwrap();
        drop(workspace);
        let calls = Arc::new(AtomicUsize::new(0));
        let state = DesktopState::with_runtime_factory_and_settings(
            store.clone(),
            SettingsStore::at(config.path().join("settings.json")),
            PathBuf::from("agents/atlas.toml"),
            {
                let calls = Arc::clone(&calls);
                Arc::new(move |_, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err("runtime must not be built".to_string())
                })
            },
        );

        let error = state
            .ask_with_sink("continue", Some(&saved.id), None, &mut |_| {})
            .unwrap_err();

        assert!(error.contains("workspace"), "{error}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(store.load(&saved.id).unwrap(), before);
    }

    #[test]
    fn deleted_default_workspace_fails_before_runtime_or_conversation_creation() {
        let data = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let mut settings = AtlasSettings::default();
        settings.workspace.default_path = Some(workspace.path().to_path_buf());
        let settings_store = SettingsStore::at(config.path().join("settings.json"));
        settings_store.save(&settings).unwrap();
        drop(workspace);
        let store = ConversationStore::at(data.path().to_path_buf());
        let calls = Arc::new(AtomicUsize::new(0));
        let state = DesktopState::with_runtime_factory_and_settings(
            store.clone(),
            settings_store,
            PathBuf::from("agents/atlas.toml"),
            {
                let calls = Arc::clone(&calls);
                Arc::new(move |_, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err("runtime must not be built".to_string())
                })
            },
        );

        let error = state
            .ask_with_sink("start", None, None, &mut |_| {})
            .unwrap_err();

        assert!(error.contains("workspace"), "{error}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn workspace_settings_flow_reconfigures_next_ask_and_never_leaks_the_key() {
        let _guard = environment_lock();
        let previous_key = std::env::var_os("DEEPSEEK_API_KEY");
        std::env::remove_var("DEEPSEEK_API_KEY");
        let root = TempDir::new().unwrap();
        let data_path = root.path().join("data");
        let workspace = root.path().join("workspace");
        let automatic = root.path().join("Atlas");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&automatic).unwrap();
        let store = ConversationStore::at(data_path.clone());
        let settings_store = SettingsStore::at(root.path().join("config/settings.json"));
        let responses = Arc::new(Mutex::new(
            vec![
                FakeResponse {
                    chunks: vec!["first answer"],
                    error: None,
                },
                FakeResponse {
                    chunks: vec!["second answer"],
                    error: None,
                },
            ]
            .into_iter()
            .collect::<VecDeque<_>>(),
        ));
        let histories = Arc::new(Mutex::new(Vec::new()));
        let runtime_calls = Arc::new(Mutex::new(Vec::<(PathBuf, Option<String>)>::new()));
        let state = DesktopState::with_runtime_factory_settings_and_workspace_resolver(
            store.clone(),
            settings_store.clone(),
            PathBuf::from("agents/atlas.toml"),
            {
                let responses = Arc::clone(&responses);
                let histories = Arc::clone(&histories);
                let runtime_calls = Arc::clone(&runtime_calls);
                Arc::new(move |workspace, effective| {
                    runtime_calls
                        .lock()
                        .unwrap()
                        .push((workspace.to_path_buf(), effective.api_key.clone()));
                    Ok(Runtime::new(AgentRegistry::new(vec![Box::new(
                        FakeAgent {
                            responses: Arc::clone(&responses),
                            histories: Arc::clone(&histories),
                        },
                    )])))
                })
            },
            Arc::new(move || Ok(automatic.clone())),
        );
        let secret = "desktop-e2e-secret";

        save_settings_impl(
            SaveSettingsInput {
                selected_provider: None,
                profile_patches: Vec::new(),
                model_limits: None,
                api_key: Some(secret.to_string()),
                clear_api_key: false,
                base_url: "https://api.deepseek.com".to_string(),
                model: "deepseek-flash".to_string(),
                history_limit: 40,
                default_workspace_path: None,
                default_permission_mode: PermissionMode::Ask,
                compaction: None,
                process_limits: None,
            },
            &state,
        )
        .unwrap();
        let first = state
            .ask_with_sink("first question", None, Some(&workspace), &mut |_| {})
            .unwrap();
        let id = ConversationId::parse(&first.metadata.id).unwrap();
        assert_eq!(
            first
                .metadata
                .workspace
                .as_ref()
                .map(|item| item.path.as_str()),
            workspace.canonicalize().unwrap().to_str()
        );

        let loaded = load_impl(&first.metadata.id, &state).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        state
            .ask_with_sink(
                "second question",
                Some(&id),
                Some(Path::new("/frontend/path/is/not/authoritative")),
                &mut |_| {},
            )
            .unwrap();
        let calls = runtime_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|(path, key)| {
            path == &workspace.canonicalize().unwrap() && key.as_deref() == Some(secret)
        }));

        let before_removal = store.load(&id).unwrap();
        std::fs::remove_dir(&workspace).unwrap();
        let error = state
            .ask_with_sink("must not run", Some(&id), None, &mut |_| {})
            .unwrap_err();
        assert!(error.contains("workspace"), "{error}");
        assert!(!error.contains(secret), "{error}");
        assert_eq!(runtime_calls.lock().unwrap().len(), 2);
        assert_eq!(store.load(&id).unwrap(), before_removal);

        let metadata_json = serde_json::to_string(&store.list().unwrap()).unwrap();
        let dto_json = serde_json::to_string(&first.metadata).unwrap();
        let sessions = atlas_agentic::sessions::SessionStore::new(
            &data_path,
            atlas_agentic::observability::ObservabilityConfig::default().session,
        )
        .unwrap();
        let history = std::fs::read_to_string(sessions.find(&id).unwrap().unwrap()).unwrap();
        assert!(!metadata_json.contains(secret), "{metadata_json}");
        assert!(!dto_json.contains(secret), "{dto_json}");
        assert!(!history.contains(secret), "{history}");

        match previous_key {
            Some(value) => std::env::set_var("DEEPSEEK_API_KEY", value),
            None => std::env::remove_var("DEEPSEEK_API_KEY"),
        }
    }
    #[test]
    fn saved_requests_exclude_duplicates_but_allow_other_chats_and_release_after_failure() {
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().join("history"));
        let first = store
            .create_turn_with_workspace("one", "answer", Some(data.path()))
            .unwrap();
        let second = store
            .create_turn_with_workspace("two", "answer", Some(data.path()))
            .unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let calls = Arc::new(AtomicUsize::new(0));
        let factory_calls = calls.clone();
        let state = DesktopState::with_runtime_factory(
            store,
            40,
            Arc::new(move || {
                if factory_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(3));
                }
                Err("fake provider failure".to_string())
            }),
        );
        let running_state = state.clone();
        let running_id = first.id.clone();
        let running = std::thread::spawn(move || {
            running_state.ask_with_sink("continue", Some(&running_id), None, &mut |_| {})
        });
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let duplicate = state.ask_with_sink("duplicate", Some(&first.id), None, &mut |_| {});
        let other = state.ask_with_sink("other chat", Some(&second.id), None, &mut |_| {});
        release_tx.send(()).unwrap();
        assert!(running
            .join()
            .unwrap()
            .unwrap_err()
            .contains("fake provider failure"));
        assert!(duplicate.unwrap_err().contains("already running"));
        assert!(other.unwrap_err().contains("fake provider failure"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let retry = state.ask_with_sink("retry", Some(&first.id), None, &mut |_| {});
        assert!(retry.unwrap_err().contains("fake provider failure"));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn pending_approvals_resolve_independently() {
        let approvals = PendingApprovals::default();
        let first = approvals.register("first-chat").unwrap();
        let second = approvals.register("second-chat").unwrap();
        approvals
            .resolve("second-chat", AuthorizationDecision::Deny)
            .unwrap();
        assert_eq!(
            second.recv_timeout(Duration::from_secs(1)).unwrap(),
            AuthorizationDecision::Deny
        );
        assert!(matches!(
            first.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        approvals
            .resolve("first-chat", AuthorizationDecision::Allow)
            .unwrap();
        assert_eq!(
            first.recv_timeout(Duration::from_secs(1)).unwrap(),
            AuthorizationDecision::Allow
        );
    }
    #[test]
    fn compact_rejects_invalid_arguments_or_missing_owner_before_provider_setup() {
        use atlas_agentic::tasks::{TaskRequest, COMPACT_TASK_ID};
        let data = TempDir::new().unwrap();
        let store = ConversationStore::at(data.path().join("history"));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let state = DesktopState::with_runtime_factory(
            store,
            40,
            Arc::new(move || {
                seen.fetch_add(1, Ordering::SeqCst);
                Err("must not construct provider".into())
            }),
        );
        assert!(super::list_tasks().iter().any(|t| t.id == COMPACT_TASK_ID));
        for task_id in ["unknown", COMPACT_TASK_ID] {
            let task = TaskRequest {
                task_id: task_id.into(),
                arguments: serde_json::json!({}),
                conversation_id: None,
            };
            assert!(super::execute_task(task, &state, &mut |_| {})
                .unwrap_err()
                .contains(if task_id == COMPACT_TASK_ID {
                    "saved conversation"
                } else {
                    "Unknown task"
                }));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[cfg(all(test, unix))]
mod process_limit_settings_tests {
    use super::*;
    use atlas_agentic::{
        process_limits::ProcessLimits,
        tools::{register_process_tools_in_scope, ToolRegistry},
    };
    use serde_json::json;

    fn input(limits: Option<ProcessLimits>) -> SaveSettingsInput {
        let mut value = json!({"apiKey":null,"clearApiKey":false,"baseUrl":"https://api.deepseek.com", "model":"deepseek-flash","historyLimit":40,"defaultWorkspacePath":null,"defaultPermissionMode":"ask"});
        if let Some(limits) = limits {
            value["processLimits"] = serde_json::to_value(limits).unwrap();
        }
        serde_json::from_value(value).unwrap()
    }

    fn registry(
        state: &DesktopState,
        path: &Path,
    ) -> (atlas_agentic::tools::ProcessScope, ToolRegistry) {
        let client = state.processes.initialize("limits-test").unwrap();
        let scope = state
            .processes
            .resolve(
                "limits-test",
                &client,
                &crate::process_commands::ProcessContext {
                    conversation_id: None,
                    scope_id: None,
                },
            )
            .unwrap();
        let mut tools = ToolRegistry::empty();
        register_process_tools_in_scope(&mut tools, path, scope.clone());
        (scope, tools)
    }

    fn start(tools: &ToolRegistry) -> Result<atlas_agentic::tools::ToolResult, String> {
        tools.execute(&atlas_agentic::agent_output::AgentOutput::ToolCall {
            tool: "exec_command".into(),
            message: None,
            args: json!({"command":"sleep 20","lifetime":"background","yield_time_ms":0}),
        })
    }

    #[test]
    fn saved_limits_round_trip_and_legacy_saves_preserve_them() {
        let _environment = super::tests::environment_lock();
        let root = tempfile::tempdir().unwrap();
        let settings = SettingsStore::at(root.path().join("settings.json"));
        let state = DesktopState::new_with_settings(
            ConversationStore::at(root.path().join("data")),
            settings.clone(),
        );
        let view = save_settings_impl(
            input(Some(ProcessLimits {
                per_chat: 2,
                total: 3,
            })),
            &state,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(view).unwrap()["processLimits"],
            json!({"perChat":2,"total":3})
        );
        save_settings_impl(input(None), &state).unwrap();
        assert_eq!(
            settings.load().unwrap().processes,
            ProcessLimits {
                per_chat: 2,
                total: 3
            }
        );
        let restarted = DesktopState::new_with_settings(
            ConversationStore::at(root.path().join("data")),
            settings,
        );
        assert_eq!(
            serde_json::to_value(load_settings_impl(&restarted).unwrap()).unwrap()["processLimits"],
            json!({"perChat":2,"total":3})
        );
    }

    #[test]
    fn saving_lower_limits_immediately_blocks_new_commands_in_existing_scopes() {
        let _environment = super::tests::environment_lock();
        let root = tempfile::tempdir().unwrap();
        let settings = SettingsStore::at(root.path().join("settings.json"));
        let saved = AtlasSettings {
            processes: ProcessLimits {
                per_chat: 2,
                total: 2,
            },
            ..Default::default()
        };
        settings.save(&saved).unwrap();
        let state = DesktopState::new_with_settings(
            ConversationStore::at(root.path().join("data")),
            settings,
        );
        load_settings_impl(&state).unwrap();
        let (scope, tools) = registry(&state, root.path());
        start(&tools).unwrap();
        start(&tools).unwrap();
        save_settings_impl(
            input(Some(ProcessLimits {
                per_chat: 1,
                total: 1,
            })),
            &state,
        )
        .unwrap();
        assert!(scope.list().unwrap().iter().all(|entry| entry.running));
        assert!(start(&tools).is_err());
        scope.close(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn failed_settings_publication_does_not_change_the_active_policy() {
        let _environment = super::tests::environment_lock();
        let root = tempfile::tempdir().unwrap();
        let settings = SettingsStore::at_with_publisher(
            root.path().join("settings.json"),
            |source, destination| {
                if destination.exists() {
                    Err(std::io::Error::other("injected publication failure"))
                } else {
                    std::fs::rename(source, destination)
                }
            },
        );
        let saved = AtlasSettings {
            processes: ProcessLimits {
                per_chat: 2,
                total: 2,
            },
            ..Default::default()
        };
        settings.save(&saved).unwrap();
        let state = DesktopState::new_with_settings(
            ConversationStore::at(root.path().join("data")),
            settings.clone(),
        );
        load_settings_impl(&state).unwrap();
        let (scope, tools) = registry(&state, root.path());
        start(&tools).unwrap();
        assert!(save_settings_impl(
            input(Some(ProcessLimits {
                per_chat: 1,
                total: 1
            })),
            &state
        )
        .is_err());
        start(&tools).unwrap();
        assert!(start(&tools).is_err());
        assert_eq!(
            settings.load().unwrap().processes,
            ProcessLimits {
                per_chat: 2,
                total: 2
            }
        );
        scope.close(Duration::from_secs(2)).unwrap();
    }
}
