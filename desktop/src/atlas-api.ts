import type { AgentCommand, AgentRunsApi, AgentRunView } from "./agent-types";
import type { ProcessContext, ProcessesApi, ProcessInfo, ProcessOutput } from "./process-types";
import type { McpOnboardingApi, McpSettingsView, McpCheckEvent, McpCheckResult } from "./mcp-types";
import { Channel, invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open } from "@tauri-apps/plugin-dialog";
import type { SkillsApi, SkillCatalog, SkillDocument, SkillPreview, SkillInfo, LocalSkillPreview, SkillInstallResult, SkillSearchResult } from "./skills-types";

import type {
  McpConnectionStatus,
  TaskDescriptor,
  TaskResult,
  ChatEvent,
  Conversation,
  ConversationAskResult,
  ConversationMetadata,
  ModelInfo,
  ModelDiscoveryInput,
  ModelSource,
  PermissionMode,
  SaveSettingsInput,
  SettingsView,
  Workspace,
} from "./types";

export interface AtlasApi extends SkillsApi, McpOnboardingApi, ProcessesApi, AgentRunsApi {
  listMcpConnections(): Promise<McpConnectionStatus[]>;
  connectMcpServer(server: string): Promise<void>;
  disconnectMcpServer(server: string): Promise<void>;
  cancelMcpConnection(server: string): Promise<void>;
  listAgentCommands?(context: {conversationId: string | null; workspacePath: string | null}): Promise<AgentCommand[]>;
  listTasks(): Promise<TaskDescriptor[]>;
  loadCompaction?(id: string): Promise<import("./types").EventCompactionView>;
  runTask(taskId: string, args: Record<string, unknown>, conversationId: string | null, onEvent: (event: ChatEvent) => void): Promise<TaskResult>;
  cancelCompaction(id: string): Promise<void>;
  compactConversation(id: string, onEvent: (event: ChatEvent) => void): Promise<import("./types").CompactionResult>;
  listConversations(): Promise<ConversationMetadata[]>;
  loadConversation(id: string): Promise<Conversation>;
  submitTurnInput?(context: ProcessContext, requestId: string, inputId: string, content: string): Promise<{id: string; accepted: boolean; finished: boolean}>;
  stopChatRequest?(context: ProcessContext, requestId: string, snapshot?: {responseEpoch: number; displayedBytes: number}): Promise<void>;
  ask(
    prompt: string,
    conversationId: string | null,
    workspacePath: string | null,
    permissionMode: PermissionMode,
    onEvent: (event: ChatEvent) => void,
    /** Required for drafts; obtain it through openProcessScope. Saved chats use native metadata ownership. */
    processScopeId?: string | null,
  ): Promise<ConversationAskResult>;
  renameConversation(id: string, title: string): Promise<ConversationMetadata>;
  deleteConversation(id: string): Promise<void>;
  loadSettings(): Promise<SettingsView>;
  saveSettings(input: SaveSettingsInput): Promise<SettingsView>;
  listModels(request?: ModelDiscoveryInput): Promise<ModelInfo[]>;
  setModel(model: string, source?: ModelSource | null): Promise<SettingsView>;
  chooseWorkspace(): Promise<string | null>;
  validateWorkspace(path: string): Promise<Workspace>;
  assignConversationWorkspace(id: string, path: string): Promise<ConversationMetadata>;
  setConversationPermissionMode(
    id: string,
    permissionMode: PermissionMode,
  ): Promise<ConversationMetadata>;
  resolveToolApproval(id: string, allow: boolean): Promise<void>;
  cancelToolApprovals(): Promise<void>;
  toggleFullscreen(): Promise<boolean>;
}

export function createTauriAtlasApi(): AtlasApi {
  let processClient: Promise<string> | null = null;
  const client = () => {
    if (!processClient) processClient = invoke<string>("initialize_process_client").catch(error => {processClient = null; throw error;});
    return processClient;
  };
  return {
    listAgentRuns: async (context) => invoke<AgentRunView[]>("list_agent_runs", {client: await client(), context}),
    cancelAgentRun: async (context, runId) => invoke<AgentRunView>("cancel_agent_run", {client: await client(), context, runId}),
    resolveAgentRunApproval: async (context, runId, approvalId, allow) => invoke<void>("resolve_agent_run_approval", {client: await client(), context, runId, approvalId, allow}),
    openProcessScope: async (context) => invoke<{scopeId: string}>("open_process_scope", {client: await client(), context}),
    releaseProcessScope: async (context) => invoke<void>("release_process_scope", {client: await client(), context}),
    listProcesses: async (context) => invoke<ProcessInfo[]>("list_processes", {client: await client(), context}),
    readProcessOutput: async (context, sessionId, cursor) => invoke<ProcessOutput>("read_process_output", {client: await client(), context, sessionId, cursor}),
    stopProcess: async (context, sessionId) => invoke<ProcessOutput>("stop_process", {client: await client(), context, sessionId}),
    installSkills: (sources, scope, context) => invoke<SkillInstallResult[]>("install_skills", {sources, scope, context}),
    searchSkills: (query, scope, context) => invoke<SkillSearchResult[]>("search_skills", {query, scope, context}),
    createSkill: (input, scope, context) => invoke<SkillInfo>("create_skill", {input, scope, context}),
    updateSkillDocument: (id, content, fingerprint, context) => invoke<SkillInfo>("update_skill_document", {id, content, fingerprint, context}),
    chooseSkillImport: async (kind) => {
      const selected = await open({directory: kind === "folder", multiple: false,
        ...(kind === "file" ? {filters: [{name: "Skill Markdown", extensions: ["md"]}]} : {})});
      return typeof selected === "string" ? selected : null;
    },
    previewLocalSkills: (path) => invoke<LocalSkillPreview[]>("preview_local_skills", {path}),
    installLocalSkill: (path, fingerprint, scope, context) => invoke<SkillInfo>("install_local_skill", {path, fingerprint, scope, context}),
    listSkills: (context) => invoke<SkillCatalog>("list_skills", {context}),
    readSkill: (id, context) => invoke<SkillDocument>("read_skill", {id, context}),
    previewSkillImport: (url) => invoke<SkillPreview[]>("preview_skill_import", {url}),
    installSkill: (source, scope, replace, context) => invoke<SkillInfo>("install_skill", {source, scope, replace, context}),
    setSkillEnabled: (id, enabled, context) => invoke<SkillInfo>("set_skill_enabled", {id, enabled, context}),
    loadMcpSettings: () => invoke<McpSettingsView>("load_mcp_settings"),
    addMcpServer: (fingerprint, name, server) => invoke<McpSettingsView>("add_mcp_server", {fingerprint, name, server}),
    inspectMcpServer: (request, onEvent) => invoke<McpCheckResult>("inspect_mcp_server", {request, channel: new Channel<McpCheckEvent>(onEvent)}),
    resolveMcpInspectionApproval: (id, approvalId, allow) => invoke<void>("resolve_mcp_inspection_approval", {id, approvalId, allow}),
    cancelMcpInspection: (id) => invoke<void>("cancel_mcp_inspection", {id}),
    listMcpConnections: () => invoke<McpConnectionStatus[]>("list_mcp_connections"),
    connectMcpServer: (server) => invoke<void>("connect_mcp_server", { server }),
    disconnectMcpServer: (server) => invoke<void>("disconnect_mcp_server", { server }),
    cancelMcpConnection: (server) => invoke<void>("cancel_mcp_connection", { server }),
    listAgentCommands: (context) => invoke<AgentCommand[]>("list_agent_commands", {context}),
    loadCompaction: id => invoke<import("./types").EventCompactionView>("load_compaction", {id}),
    listTasks: () => invoke<TaskDescriptor[]>("list_tasks"),
    runTask: (taskId, args, conversationId, onEvent) => {
      const channel = new Channel<ChatEvent>(onEvent);
      return invoke<TaskResult>("run_task", {request: {taskId, arguments: args, conversationId}, channel});
    },
    cancelCompaction: (id) => invoke<void>("cancel_compaction", { id }),
    compactConversation: (id, onEvent) => {
      const channel = new Channel<ChatEvent>(onEvent);
      return invoke<import("./types").CompactionResult>("compact_conversation", { id, channel });
    },
    listConversations: () => invoke<ConversationMetadata[]>("list_conversations"),
    loadConversation: (id) => invoke<Conversation>("load_conversation", { id }),
    submitTurnInput: async (context, requestId, inputId, content) => invoke("submit_chat_input", {client: await client(), context, requestId, inputId, content}),
    stopChatRequest: async (context, requestId, snapshot) => invoke("stop_chat_request", {client: await client(), context, requestId, ...snapshot}),
    ask: async (prompt, conversationId, workspacePath, permissionMode, onEvent, processScopeId) => {
      if (!conversationId && !processScopeId) throw new Error("Open a draft process scope before sending a request");
      const channel = new Channel<ChatEvent>((message) => {
        onEvent(message);
      });
      return invoke<ConversationAskResult>("ask", {
        prompt,
        conversationId,
        workspacePath,
        permissionMode,
        channel,
        processClient: await client(),
        processScopeId: processScopeId ?? null,
      });
    },
    renameConversation: (id, title) =>
      invoke<ConversationMetadata>("rename_conversation", { id, title }),
    deleteConversation: async (id) => {
      await invoke("delete_conversation", { id });
    },
    loadSettings: () => invoke<SettingsView>("load_settings"),
    saveSettings: (input) => invoke<SettingsView>("save_settings", { input }),
    listModels: (request) => invoke<ModelInfo[]>("list_models", request ? { request } : undefined),
    setModel: (model, source) => invoke<SettingsView>("set_model", source ? { model, source } : { model }),
    chooseWorkspace: async () => {
      const selected = await open({ directory: true, multiple: false });
      return typeof selected === "string" ? selected : null;
    },
    validateWorkspace: (path) => invoke<Workspace>("validate_workspace", { path }),
    assignConversationWorkspace: (id, path) =>
      invoke<ConversationMetadata>("assign_conversation_workspace", { id, path }),
    setConversationPermissionMode: (id, permissionMode) =>
      invoke<ConversationMetadata>("set_conversation_permission_mode", {
        id,
        permissionMode,
      }),
    resolveToolApproval: async (id, allow) => {
      await invoke("resolve_tool_approval", { id, allow });
    },
    cancelToolApprovals: async () => {
      await invoke("cancel_tool_approvals");
    },
    toggleFullscreen: async () => {
      const window = getCurrentWindow();
      const fullscreen = !(await window.isFullscreen());
      await window.setFullscreen(fullscreen);
      return fullscreen;
    },
  };
}
