import {createEventCompactionView} from "./event-compaction-view";
import { agentRunsRevision, createAgentRuns } from "./agent-runs";
import type { ProcessOutputView } from "./process-types";
import { createCompactionStatus } from "./compaction-status";
import { taskUnavailableReason } from "./slash-commands";
import { renderMemory } from "./memory-view";
import { createComposerPicker } from "./composer-picker";
import { createChatComposer } from "./chat-composer";
import type { ChatStore } from "./chat-state";
import { renderMarkdown } from "./markdown";
import { renderSettings, updateSettingsChrome, settingsSections } from "./settings-view";
import type {
  ActivityRecord,
  ChatState,
  ChatSessionSummary,
  ModelInfo,
  ConversationMetadata,
  DisplayMessage,
  ToolActivity,
} from "./types";

function activeMetadata(state: Readonly<ChatState>): ConversationMetadata | undefined {
  return state.conversations.find(
    (conversation) => conversation.id === state.activeConversationId,
  );
}

function button(label: string, className?: string): HTMLButtonElement {
  const element = document.createElement("button");
  element.type = "button";
  element.textContent = label;
  if (className) element.className = className;
  return element;
}

function sidebarDeleteButton(title: string, status: string | undefined, onDelete: () => Promise<void>): HTMLButtonElement {
  const remove = button("", "conversation-delete");
  remove.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 6h18M9 6V4h6v2M5 6l1 14h12l1-14M10 10v6m4-6v6"/></svg>';
  remove.setAttribute("aria-label", `Delete conversation: ${title}`);
  remove.disabled = status === "streaming" || status === "loading";
  remove.title = remove.disabled ? "Wait for this conversation to finish" : "Delete conversation";
  remove.addEventListener("click", () => void onDelete());
  return remove;
}

function chatIsBusy(state: Readonly<ChatState>) {
  return (
    state.status === "streaming" ||
    state.status === "loading" ||
    state.workspaceBusy ||
    state.permissionBusy ||
    state.modelListStatus === "saving"
  );
}

type RenderableActivity = Pick<
  ActivityRecord,
  "summary" | "arguments" | "details"
> & { outcome: string | null; tool?: string | null };

function outcomeLabel(record: RenderableActivity): string {
  if (!record.outcome) return record.summary;
  const outcome = `${record.outcome[0].toUpperCase()}${record.outcome.slice(1)}`;
  return `${outcome}: ${record.summary}`;
}

function formatWorkingDuration(durationMs: number): string {
  const totalSeconds = Math.max(1, Math.round(durationMs / 1_000));
  const hours = Math.floor(totalSeconds / 3_600);
  const minutes = Math.floor((totalSeconds % 3_600) / 60);
  const seconds = totalSeconds % 60;
  return [
    hours ? `${hours}h` : null,
    hours || minutes ? `${minutes}m` : null,
    `${seconds}s`,
  ]
    .filter(Boolean)
    .join(" ");
}

function renderActivity(
  records: RenderableActivity[],
  durationMs?: number | null,
  raw = false,
): HTMLDetailsElement {
  records = records.filter((record) => record.outcome !== null || record.summary !== "Preparing answer");
  const details = document.createElement("details");
  details.className = "activity-disclosure";
  details.dataset.activity = "";
  details.setAttribute("aria-label", "Atlas activity");
  const summary = document.createElement("summary");
  summary.textContent = `Activity (${records.length})${
    durationMs == null ? "" : ` · Worked for ${formatWorkingDuration(durationMs)}`
  }`;
  const timeline = document.createElement("div");
  timeline.className = "activity-timeline";
  for (const record of records) {
    const row = document.createElement("section");
    row.className = "activity-row";
    row.dataset.activityOutcome = record.outcome ?? "status";
    const heading = document.createElement("strong");
    heading.textContent = outcomeLabel(record);
    row.append(heading);
    for (const [label, value] of [
      ["Arguments", record.arguments],
      ["Output", record.details],
    ] as const) {
      if (!value) continue;
      const caption = document.createElement("span");
      caption.className = "activity-detail-label";
      caption.textContent = label;
      const formattedOutput = label === "Output" && !raw;
      const pre = formattedOutput ? terminalOutput(value, value) : document.createElement("pre");
      if (!formattedOutput) pre.textContent = !raw && label === "Arguments" ? toolCommand(record.tool ?? null, value) : value;
      row.append(caption, pre);
    }
    timeline.append(row);
  }
  details.append(summary, timeline);
  return details;
}

function renderCurrentTool(
  records: ToolActivity[],
  sessionId: string,
  previous: HTMLElement | null,
): HTMLElement | null {
  let current: ToolActivity | undefined;
  for (let index = records.length - 1; index >= 0; index--) {
    if (records[index].kind === "tool") { current = records[index]; break; }
  }
  if (!current || current.status === "succeeded" || current.status === "failed" || current.status === "denied") return null;
  // A running delegation is represented by its child card, not a duplicate terminal.
  if (current.tool === "call_agent" && current.status === "running") return null;
  const card = document.createElement("section");
  card.className = "current-tool tool-terminal";
  card.dataset.currentTool = current.id;
  card.dataset.sessionId = sessionId;
  card.dataset.toolStatus = current.status;
  card.setAttribute("aria-label", "Current tool call");
  const labels: Record<ToolActivity["status"], string> = {
    requested: "Waiting to run", waiting: "Waiting for approval", running: "Running",
    succeeded: "Completed", failed: "Failed", denied: "Denied", status: "Waiting to run",
  };
  const header = document.createElement("div");
  header.className = "tool-terminal-header";
  const icon = document.createElement("span");
  icon.className = "tool-terminal-icon";
  icon.textContent = ">_";
  icon.setAttribute("aria-hidden", "true");
  const name = document.createElement("code");
  name.textContent = current.tool;
  const status = document.createElement("span");
  status.className = "tool-terminal-status";
  status.setAttribute("role", "status");
  status.textContent = labels[current.status];
  header.append(icon, name, status);
  const command = document.createElement("pre");
  command.className = "tool-terminal-command";
  command.textContent = toolCommand(current.tool, current.arguments);
  command.hidden = !command.textContent;
  let output = terminalOutput(current.details,
    current.status === "running" ? "Waiting for output…" : current.summary);
  // Keep the reader's position when the same call receives another event.
  const sameCall = previous?.dataset.sessionId === sessionId && previous.dataset.currentTool === current.id;
  const oldOutput = sameCall ? previous.querySelector<HTMLElement>(".tool-terminal-output") : null;
  const details = renderActivity([{
    summary: current.summary, arguments: current.arguments,
    details: current.details, outcome: current.status,
  }], undefined, true);
  delete details.dataset.activity;
  details.className = "tool-terminal-details";
  details.querySelector("summary")!.textContent = "Call details";
  details.open = !!sameCall && !!previous.querySelector<HTMLDetailsElement>(".tool-terminal-details")?.open;
  if (oldOutput && oldOutput.textContent === output.textContent) output = oldOutput as HTMLPreElement;
  card.append(header, command, output, details);
  return card;
}

function toolCommand(tool: string | null, argumentsText: string | null): string {
  if (!argumentsText) return "";
  if (tool === "exec_command") {
    try {
      const args = JSON.parse(argumentsText);
      if (typeof args?.command === "string") return `$ ${args.command}`;
    } catch { /* Keep malformed or legacy arguments readable as plain text. */ }
  }
  return argumentsText;
}

function terminalOutput(details: string | null, fallback: string): HTMLPreElement {
  const pre = document.createElement("pre");
  pre.className = "tool-terminal-output";
  pre.tabIndex = 0;
  pre.setAttribute("aria-label", "Tool output");
  let text = details ?? fallback;
  if (details) {
    try {
      const result = JSON.parse(details);
      const selected = result?.result?.execution ? result.result : result?.execution ? result : null;
      if (selected && typeof selected.text === "string") {
        let selectedText = selected.text;
        if (selected.format === "json" && selected.complete_result === true && selected.truncated === false &&
            ["exec_command", "read_process", "stop_process"].includes(selected.execution?.tool)) {
          try { selectedText = processOutput(JSON.parse(selected.text)) ?? selectedText; }
          catch { /* A malformed or legacy payload remains literal text. */ }
        }
        const lines = [selectedText];
        if (selected.truncated) lines.push("[Selected output was limited; use the cursor to read another page.]");
        if (selected.retention_loss) lines.push("[Earlier output was dropped from the retained buffer.]");
        if (typeof selected.error === "string" && selected.error) lines.push(`[error] ${selected.error}`);
        pre.textContent = lines.filter(Boolean).join("\n") || "No output returned.";
        return pre;
      }
      text = processOutput(result) ?? text;
    } catch { /* Result details may be plain text or a bounded JSON fragment. */ }
  }
  pre.textContent = text;
  return pre;
}

function processOutput(value: unknown): string | null {
  if (!value || typeof value !== "object") return null;
  const result = value as Record<string, unknown>;
  if (typeof result.stdout !== "string" && typeof result.stderr !== "string") return null;
  const lines: string[] = [];
  if (typeof result.tail_lines === "number" && Number.isSafeInteger(result.tail_lines) && result.tail_lines > 0 && result.tail_lines <= 1000) {
    lines.push(`[Tail: up to ${result.tail_lines} lines per stream]`);
  }
  if (result.display_truncated === true) lines.push("[Display shortened; positions describe full captured output]");
  lines.push(...processPosition("stdout", result.stdout_view));
  if (typeof result.stdout === "string") lines.push(result.stdout);
  const stderrPosition = processPosition("stderr", result.stderr_view);
  lines.push(...stderrPosition);
  if (typeof result.stderr === "string" && result.stderr) {
    lines.push(`${stderrPosition.length ? "" : "[stderr]\n"}${result.stderr}`);
  }
  if (result.stdout_truncated || result.stderr_truncated) lines.push("[Earlier output was truncated]");
  if (typeof result.error === "string" && result.error) lines.push(result.error);
  if (result.exit_code != null) lines.push(`[exit ${result.exit_code}]`);
  if (typeof result.session_id === "string") lines.push(`[session ${result.session_id}${result.running === true ? " · running" : ""}]`);
  return lines.filter(Boolean).join("\n") || "No output returned.";
}

function processPosition(stream: "stdout" | "stderr", value: unknown): string[] {
  if (!value || typeof value !== "object") return [];
  const view = value as ProcessOutputView;
  const nonnegative = (n: unknown): n is number => typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
  if (![view.start_byte, view.end_byte, view.total_bytes, view.total_lines, view.returned_lines].every(nonnegative)
      || view.start_byte > view.end_byte || view.end_byte > view.total_bytes
      || typeof view.has_more !== "boolean" || typeof view.older_output_dropped !== "boolean"
      || typeof view.starts_mid_line !== "boolean") return [];
  const empty = view.start_line === null && view.end_line === null && view.returned_lines === 0;
  if (!empty && (!nonnegative(view.start_line) || !nonnegative(view.end_line)
      || view.start_line < 1 || view.end_line < view.start_line || view.end_line > view.total_lines)) return [];
  const range = empty ? "no readable lines at capture" : `captured lines ${view.start_line}–${view.end_line} of ${view.total_lines}`;
  const lines = [`[${stream} · ${range} · bytes ${view.start_byte}–${view.end_byte} of ${view.total_bytes} (end exclusive)]`];
  if (nonnegative(view.lines_after) && view.lines_after > 0) lines.push(`[${view.lines_after} line(s) after this range]`);
  lines.push(view.has_more ? "[Pending bytes at capture]" : "[Latest readable output at capture]");
  if (view.older_output_dropped) lines.push(`[Older ${stream} output was dropped from the buffer]`);
  if (view.starts_mid_line) lines.push(`[First ${stream} line is partial]`);
  return lines;
}

function renderMessage(message: DisplayMessage, previousActivity?: HTMLDetailsElement): HTMLElement {
  const article = document.createElement("article");
  article.className = `message message-${message.role} delivery-${message.delivery}`;
  article.dataset.messageRole = message.role;
  const label = document.createElement("div");
  label.className = "message-label";
  label.textContent = message.role === "assistant" ? "Atlas" : "You";
  if (message.interrupted || message.inputStatus) {
    const status = document.createElement("span"); status.className = "message-input-status";
    status.textContent = message.interrupted ? "Stopped" : message.delivery === "failed" ? "Not applied" : message.inputStatus === "received" ? "Received" : "Pending";
    label.append(" · ", status);
  }
  const content = document.createElement("div");
  content.className = "message-content";
  const renderedContent =
    message.content || (message.delivery === "pending" ? message.progressPreview || message.progressMessage || "Thinking…" : "");
  if (message.role === "assistant" && message.content) {
    renderMarkdown(content, renderedContent);
  } else {
    content.textContent = renderedContent;
  }
  article.append(label);
  if (message.role === "assistant" && message.activity?.length) {
    article.append(previousActivity ?? renderActivity(message.activity, message.activityDurationMs));
  }
  article.append(content);
  if (message.delivery === "failed") {
    const failed = document.createElement("div");
    failed.className = "message-failed";
    failed.textContent = "Not saved — retry from the composer.";
    if (message.failureReason) {
      const reason = document.createElement("div");
      reason.className = "message-failure-reason";
      reason.setAttribute("role", "alert");
      reason.textContent = `Request failed: ${message.failureReason}`;
      failed.prepend(reason);
    }
    article.append(failed);
  }
  return article;
}

export function mountChat(root: HTMLElement, store: ChatStore): () => void {
  let sidebarOpen = false;
  let sidebarCollapsed = false;
  let actionsOpen = false;
  let renameOpen = false;
  let renameValue = "";
  let renderedState: Readonly<ChatState> | null = null;

  root.innerHTML = `
    <div class="atlas-shell">
      <aside class="sidebar" data-sidebar></aside>
      <main class="chat-main" data-main>
        <div data-chat-screen>
          <header class="chat-header" data-chat-header></header>
          <div class="notice-area"><div data-notices></div></div>
          <section class="messages" aria-label="Conversation messages" aria-live="polite" data-messages></section>
        </div>
        <div data-settings-screen></div>
      </main>
    </div>`;

  const shell = root.querySelector<HTMLElement>(".atlas-shell")!;
  const sidebar = root.querySelector<HTMLElement>("[data-sidebar]")!;
  const main = root.querySelector<HTMLElement>("[data-main]")!;
  const chatScreen = root.querySelector<HTMLElement>("[data-chat-screen]")!;
  const settingsScreen = root.querySelector<HTMLElement>("[data-settings-screen]")!;
  const header = root.querySelector<HTMLElement>("[data-chat-header]")!;
  const notices = root.querySelector<HTMLElement>("[data-notices]")!;
  const messages = root.querySelector<HTMLElement>("[data-messages]")!;
  const dialog = document.createElement("dialog");
  dialog.className = "rename-dialog";
  dialog.setAttribute("role", "dialog");
  dialog.setAttribute("aria-labelledby", "rename-title");
  dialog.addEventListener("close", () => {
    renameOpen = false;
  });

  const composer = createChatComposer(
    store,
    () => syncComposerRequest(() => store.send()),
    (task) => syncComposerRequest(() => store.runTask(task, {})),
  );
  async function syncComposerRequest(start: () => Promise<void>): Promise<void> {
    const owner = store.getState().activeSessionId;
    const sending = start();
    const clearedDraft = store.getState().draftText;
    composer.replaceDraft(clearedDraft);
    await sending;
    if (store.getState().activeSessionId !== owner) return;
    if (composer.textarea.value === clearedDraft) {
      composer.replaceDraft(store.getState().draftText);
    } else {
      store.setDraft(composer.textarea.value);
    }
  }
  const compactionStatus = createCompactionStatus(
    () => {void store.cancelCompaction();},
    () => {void syncComposerRequest(() => store.retryCompaction());},
  );
  const eventCompaction=createEventCompactionView(()=>{
    const task=store.getState().tasks.find(task=>task.id==="conversation.compact");
    if(task)void syncComposerRequest(()=>store.runTask(task,{depth:"deep"},{preserveDraft:true}));
  });
  notices.before(compactionStatus.element,eventCompaction.element);
  const agentRuns = createAgentRuns({list: store.listAgentRuns, cancel: store.cancelAgentRun, approve: store.resolveAgentRunApproval}, {inline: true});
  chatScreen.append(composer.element, dialog);
  composer.replaceDraft(store.getState().draftText);

  const isCompactSidebar = () =>
    typeof window.matchMedia === "function" &&
    window.matchMedia("(max-width: 820px)").matches;

  const sidebarExpanded = () =>
    isCompactSidebar() ? sidebarOpen : !sidebarCollapsed;

  const toggleSidebar = () => {
    if (isCompactSidebar()) sidebarOpen = !sidebarOpen;
    else sidebarCollapsed = !sidebarCollapsed;
    renderSidebar(store.getState());
    renderNow(store.getState());
  };

  const focusComposer = () => composer.focus();
  const chooseWorkspace = async () => {
    if (store.getState().activeConversationId) await store.changeActiveWorkspace();
    else await store.chooseWorkspaceForDraft();
    focusComposer();
  };

  const appendSessionStatus = (item: HTMLButtonElement, session: ChatSessionSummary) => {
    const label = session.needsApproval ? "Needs approval"
      : session.status === "streaming" ? "Working"
      : session.status === "error" ? "Failed" : null;
    if (!label) return;
    const badge = document.createElement("span");
    badge.className = "conversation-status";
    badge.textContent = label;
    item.append(badge);
  };

  const renderSidebar = (state: Readonly<ChatState>) => {
    const isBusy = chatIsBusy(state);
    shell.classList.toggle("sidebar-collapsed", sidebarCollapsed && state.screen !== "settings");
    shell.classList.toggle("settings-open", state.screen === "settings");
    sidebar.className = state.screen === "settings" ? "sidebar settings-sidebar" : `sidebar${sidebarOpen ? " open" : ""}`;
    if (state.screen === "settings") {
      if (sidebar.querySelector("[data-settings-category]")) {
        for (const item of sidebar.querySelectorAll<HTMLButtonElement>("[data-settings-category]")) {
          if (item.dataset.settingsCategory === state.settingsSection) {
            const changed = !item.hasAttribute("aria-current");
            item.setAttribute("aria-current", "page");
            if (changed) item.scrollIntoView?.({block: "nearest", inline: "nearest"});
          } else item.removeAttribute("aria-current");
        }
        sidebar.querySelector<HTMLButtonElement>("[data-back-to-chat]")!.disabled = state.settingsStatus === "saving";
        return;
      }
      sidebar.innerHTML = `<div class="brand"><img class="brand-mark" src="/atlas-compass.svg" alt="" /><span><strong>Atlas</strong><small>Your assistant, your way</small></span></div>`;
      const back = button("← Back to chat", "settings-back");
      back.dataset.backToChat = "";
      back.disabled = state.settingsStatus === "saving";
      back.addEventListener("click", () => { sidebarOpen = false; store.backToChat(); focusComposer(); });
      const heading = document.createElement("h2");
      heading.className = "settings-sidebar-heading";
      heading.textContent = "Settings";
      const nav = document.createElement("nav");
      nav.className = "settings-category-nav";
      nav.setAttribute("aria-label", "Settings categories");
      for (const [id, section] of Object.entries(settingsSections)) {
        const item = button(section.title, "settings-category-item");
        const paths: Record<string, string> = {
          models: '<rect x="4" y="4" width="16" height="12" rx="2"/><path d="M8 20h8m-4-4v4"/>',
          compaction: '<path d="M5 4h14M5 20h14m-7-13v10m-4-6 4 4 4-4"/>',
          skills: '<path d="m12 3 3 6 6 3-6 3-3 6-3-6-6-3 6-3z"/>',
          connections: '<path d="m10 13 4-4m-6 6-1 1a4 4 0 0 1-6-6l4-4a4 4 0 0 1 6 0m2 3 1-1a4 4 0 0 1 6 6l-4 4a4 4 0 0 1-6 0"/>',
          workspace: '<path d="M3 7V5h6l2 2h10v12H3Z"/>',
          permissions: '<path d="m12 3 8 3v5c0 5-8 10-8 10S4 16 4 11V6Z"/><path d="m8 12 3 3 5-6"/>',
        };
        item.insertAdjacentHTML("afterbegin", `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${paths[id]}</svg>`);
        item.dataset.settingsCategory = id;
        if (state.settingsSection === id) item.setAttribute("aria-current", "page");
        item.addEventListener("click", () => {
          store.selectSettingsSection(id as ChatState["settingsSection"]);
          sidebar.querySelector<HTMLButtonElement>(`[data-settings-category="${id}"]`)?.focus({preventScroll: true});
        });
        nav.append(item);
      }
      const footer = document.createElement("p");
      footer.className = "settings-sidebar-footer";
      footer.textContent = "Make Atlas feel like yours.";
      sidebar.append(back, heading, nav, footer);
      return;
    }
    sidebar.innerHTML = `
      <div class="brand"><img class="brand-mark" src="/atlas-compass.svg" alt="" /><span><strong>Atlas</strong><small>Computer assistant</small></span></div>
      <section class="workspace-card" aria-label="Active workspace" data-workspace-card>
        <div class="workspace-card-icon" aria-hidden="true">⌘</div>
        <div class="workspace-card-copy"><span>Workspace</span><strong data-workspace-name></strong><small data-workspace-path></small></div>
        <button type="button" class="workspace-card-action" data-workspace-action aria-label="Choose workspace folder">⌄</button>
      </section>
      <button type="button" class="new-chat" data-new-chat><span>＋</span> New chat</button>
      <div class="section-label">Conversations</div>
      <nav class="conversation-list" aria-label="Saved conversations" data-conversation-list></nav>
      <div class="sidebar-footer">
        <button type="button" class="settings-nav" data-open-settings><span aria-hidden="true">⚙</span> Settings</button>
        <p class="local-note">Private and stored locally on this device.</p>
      </div>`;

    sidebar.querySelector<HTMLElement>("[data-workspace-name]")!.textContent =
      state.activeWorkspace?.name ?? "No folder selected";
    sidebar.querySelector<HTMLElement>("[data-workspace-path]")!.textContent =
      state.activeWorkspace?.path ?? "Choose a folder to begin";

    const workspaceAction = sidebar.querySelector<HTMLButtonElement>(
      "[data-workspace-action]",
    )!;
    workspaceAction.disabled = isBusy;
    workspaceAction.addEventListener("click", chooseWorkspace);

    const newChat = sidebar.querySelector<HTMLButtonElement>("[data-new-chat]")!;
    newChat.disabled = false;
    newChat.addEventListener("click", async () => {
      actionsOpen = false;
      renameOpen = false;
      sidebarOpen = false;
      const transition = store.newChat();
      composer.replaceDraft(store.getState().draftText);
      await transition;
      focusComposer();
    });

    const openSettings = sidebar.querySelector<HTMLButtonElement>("[data-open-settings]")!;
    openSettings.disabled = state.modelListStatus === "saving" || !state.settings;
    openSettings.addEventListener("click", () => {
      sidebarOpen = false;
      store.openSettings();
    });
    if (state.settingsErrorMessage && !state.settings) {
      const settingsError = document.createElement("p");
      settingsError.className = "sidebar-status sidebar-error";
      settingsError.setAttribute("role", "alert");
      settingsError.textContent = state.settingsErrorMessage;
      const retry = button("Retry settings", "sidebar-retry");
      retry.dataset.retrySettings = "";
      retry.disabled = isBusy || state.settingsStatus === "loading";
      retry.addEventListener("click", () => void store.retrySettings());
      openSettings.insertAdjacentElement("afterend", settingsError);
      settingsError.insertAdjacentElement("afterend", retry);
    }

    const list = sidebar.querySelector<HTMLElement>("[data-conversation-list]")!;
    if (state.listStatus === "loading" && state.conversations.length === 0) {
      const loading = document.createElement("p");
      loading.className = "sidebar-status";
      loading.textContent = "Loading conversations…";
      list.append(loading);
    } else if (state.listStatus === "error" && state.conversations.length === 0) {
      const error = document.createElement("p");
      error.className = "sidebar-status sidebar-error";
      error.textContent = state.listErrorMessage ?? "Could not load conversations.";
      const retry = button("Retry", "sidebar-retry");
      retry.dataset.retryList = "";
      retry.addEventListener("click", () => void store.initialize());
      list.append(error, retry);
    } else if (state.conversationGroups.length === 0) {
      const empty = document.createElement("p");
      empty.className = "sidebar-status";
      empty.textContent = "No saved conversations yet.";
      list.append(empty);
    } else {
      for (const group of state.conversationGroups) {
        const heading = document.createElement("h2");
        heading.className = "workspace-group-title";
        heading.textContent = group.workspace?.name ?? "Unassigned";
        list.append(heading);
        for (const conversation of group.conversations) {
          const item = button(conversation.title, "conversation-item");
          item.dataset.conversationId = conversation.id;
          const session = state.sessions.find((chat) => chat.conversationId === conversation.id);
          if (session) appendSessionStatus(item, session);
          item.disabled = false;
          item.classList.toggle("active", conversation.id === state.activeConversationId);
          item.addEventListener("click", async () => {
            actionsOpen = false;
            renameOpen = false;
            sidebarOpen = false;
            focusComposer();
            await store.selectConversation(conversation.id);
          });
          const row = document.createElement("div");
          row.className = "conversation-row";
          const remove = sidebarDeleteButton(conversation.title, session?.status, async () => {
            if (!window.confirm(`Delete “${conversation.title}” and stop its processes? Its history will be moved to Atlas trash.`)) return;
            await store.deleteConversation(conversation.id);
          });
          remove.dataset.deleteConversation = conversation.id;
          row.append(item, remove);
          list.append(row);
        }
      }
    }

    const localChats = state.sessions.filter((session) => !session.conversationId);
    if (localChats.length) {
      const heading = document.createElement("h2");
      heading.className = "workspace-group-title";
      heading.textContent = "Current chats";
      list.prepend(heading);
      let previous: HTMLElement = heading;
      for (const session of localChats) {
        const item = button(session.title, "conversation-item");
        item.dataset.sessionId = session.id;
        item.classList.toggle("active", session.id === state.activeSessionId);
        appendSessionStatus(item, session);
        item.addEventListener("click", () => {
          actionsOpen = false;
          renameOpen = false;
          sidebarOpen = false;
          void store.selectSession(session.id);
          focusComposer();
        });
        const row = document.createElement("div");
        row.className = "conversation-row";
        const remove = sidebarDeleteButton(session.title, session.status, async () => {
          if (!window.confirm("Close this draft and stop its processes? No conversation history has been saved.")) return;
          await store.deleteSession(session.id);
        });
        remove.dataset.deleteSession = session.id;
        row.append(item, remove);
        previous.after(row);
        previous = row;
      }
    }
  };

  let pickerCleanups: Array<() => void> = [];
  const renderNow = (state: Readonly<ChatState>) => {
    const focusedPickerLabel = document.activeElement?.closest(".composer-picker")
      ?.querySelector<HTMLButtonElement>(".composer-picker-trigger")?.dataset.pickerLabel;
    const oldMemoryDisclosure = messages.querySelector<HTMLDetailsElement>("[data-memory-checkpoint]");
    const oldCurrentTool = messages.querySelector<HTMLElement>("[data-current-tool]");
    const oldMessageElements = messages.querySelectorAll<HTMLElement>(":scope > article[data-message-role]");
    // Chromium resets nested scroll offsets while a disclosure is disconnected.
    const activityScrollPositions = [...messages.querySelectorAll<HTMLElement>(
      ":scope > article[data-message-role] > details[data-activity] .tool-terminal-output",
    )].map(output => ({output, top: output.scrollTop, left: output.scrollLeft}));
    const focusedActivityElement = document.activeElement instanceof HTMLElement &&
      messages.contains(document.activeElement) && document.activeElement.closest("[data-activity]")
      ? document.activeElement : null;
    const focusedMemoryElement = oldMemoryDisclosure?.contains(document.activeElement) ? document.activeElement as HTMLElement : null;
    const metadata = activeMetadata(state);
    const isStreaming = state.status === "streaming";
    const isBusy = chatIsBusy(state);

    shell.classList.toggle("sidebar-collapsed", sidebarCollapsed && state.screen !== "settings");
    shell.classList.toggle("settings-open", state.screen === "settings");
    sidebar.className = state.screen === "settings" ? "sidebar settings-sidebar" : `sidebar${sidebarOpen ? " open" : ""}`;
    const sameSession = renderedState?.activeSessionId === state.activeSessionId;
    const previousScroll = messages.scrollTop;
    const followBottom = !sameSession || messages.scrollHeight - messages.clientHeight - messages.scrollTop < 48;
    if (!sameSession) composer.replaceDraft(state.draftText);
    if (!renderedState || state.screen !== renderedState.screen || state.settingsSection !== renderedState.settingsSection ||
        state.settingsStatus !== renderedState.settingsStatus || state.sessions !== renderedState.sessions ||
        state.conversations !== renderedState.conversations || state.activeSessionId !== renderedState.activeSessionId ||
        state.settings !== renderedState.settings || state.listStatus !== renderedState.listStatus ||
        state.listErrorMessage !== renderedState.listErrorMessage || state.settingsErrorMessage !== renderedState.settingsErrorMessage ||
        state.status !== renderedState.status || state.workspaceBusy !== renderedState.workspaceBusy ||
        state.activeWorkspace !== renderedState.activeWorkspace || state.modelListStatus !== renderedState.modelListStatus) {
      renderSidebar(state);
    }

    if (state.screen === "settings") {
      updateSettingsChrome(settingsScreen, state, store);
      const breadcrumb = settingsScreen.querySelector<HTMLElement>("[data-settings-breadcrumb]");
      if (breadcrumb) breadcrumb.textContent = settingsSections[state.settingsSection].title;
      const previous = renderedState;
      const editingInput = settingsScreen.contains(document.activeElement) && document.activeElement?.tagName === "INPUT";
      const draft = state.settingsDraft;
      const previousDraft = previous?.settingsDraft;
      const textEdit = editingInput && previousDraft && draft &&
        previousDraft.selectedProvider === draft.selectedProvider &&
        previousDraft.model === draft.model &&
        previousDraft.defaultWorkspace === draft.defaultWorkspace &&
        previousDraft.defaultPermissionMode === draft.defaultPermissionMode;
      if (previous?.screen === "settings" && previous.settings === state.settings &&
          previous.settingsStatus === state.settingsStatus && previous.settingsErrorMessage === state.settingsErrorMessage &&
          (previousDraft === draft || previous.settingsModels === state.settingsModels &&
            previous.settingsModelsStatus === state.settingsModelsStatus && previous.settingsModelsError === state.settingsModelsError) &&
          (previousDraft === draft || textEdit)) {
        if (draft) {
          const key = settingsScreen.querySelector<HTMLInputElement>("[data-settings-api-key]");
          const clear = settingsScreen.querySelector<HTMLInputElement>(".settings-check input");
          if (key && key.value !== draft.apiKey) key.value = draft.apiKey;
          if (clear) clear.checked = draft.clearApiKey;
        }
        return;
      }
      chatScreen.hidden = true;
      chatScreen.style.display = "none";
      settingsScreen.hidden = false;
      settingsScreen.style.display = "contents";
      main.className = "settings-main";
      const scrollPositions = new Map([...settingsScreen.querySelectorAll<HTMLElement>("[data-settings-section]")].map(page => [page.dataset.settingsSection, page.scrollTop]));
      const openAdvanced = settingsScreen.querySelector<HTMLDetailsElement>(".settings-advanced")?.open ?? false;
      const active = document.activeElement instanceof HTMLInputElement ? document.activeElement : null;
      const fieldName = active?.dataset.settingsField;
      const permissionMode = active?.hasAttribute("data-settings-permission-mode") ? active.value : null;
      const selection = active?.type === "text" || active?.type === "password" ? [active.selectionStart, active.selectionEnd] : null;
      settingsScreen.replaceChildren();
      const mobileHeader = document.createElement("header");
      mobileHeader.className = "settings-topbar";
      mobileHeader.innerHTML = `<span class="settings-breadcrumb">Settings <span aria-hidden="true">/</span> <strong data-settings-breadcrumb></strong></span>`;
      mobileHeader.querySelector<HTMLElement>("[data-settings-breadcrumb]")!.textContent = settingsSections[state.settingsSection].title;
      const settingsHost = document.createElement("div");
      settingsHost.className = "settings-scroll";
      settingsScreen.append(mobileHeader, settingsHost);
      renderSettings(settingsHost, state, store);
      for (const page of settingsHost.querySelectorAll<HTMLElement>("[data-settings-section]")) page.scrollTop = scrollPositions.get(page.dataset.settingsSection) ?? 0;
      const advanced = settingsHost.querySelector<HTMLDetailsElement>(".settings-advanced"); if (advanced) advanced.open = openAdvanced;
      if (permissionMode) settingsHost.querySelector<HTMLInputElement>(`[data-settings-permission-mode][value="${permissionMode}"]`)?.focus({preventScroll: true});
      if (fieldName && previousDraft?.selectedProvider === draft?.selectedProvider) {
        const replacement = [...settingsHost.querySelectorAll<HTMLInputElement>("[data-settings-field]")].find(input => input.dataset.settingsField === fieldName);
        replacement?.focus({preventScroll: true});
        if (replacement && selection && selection[0] !== null && selection[1] !== null) replacement.setSelectionRange(selection[0], selection[1]);
      }
      return;
    }

    const returningFromSettings = chatScreen.hidden;
    settingsScreen.hidden = true;
    settingsScreen.style.display = "none";
    chatScreen.hidden = false;
    chatScreen.style.display = "contents";
    if (returningFromSettings) composer.refreshLayout();
    main.className = "chat-main";

    header.innerHTML = `
      <button type="button" class="sidebar-toggle" data-sidebar-toggle>☰</button>
      <div class="header-title"><h1 data-active-title></h1><button type="button" data-header-workspace></button></div>
      <div class="conversation-actions"><button type="button" class="icon-button" aria-label="Toggle fullscreen" title="Toggle fullscreen (F11)" data-toggle-fullscreen>⛶</button><button type="button" class="icon-button" aria-label="Conversation actions" data-conversation-menu>•••</button><div class="action-menu" data-action-menu></div></div>`;
    const toggle = header.querySelector<HTMLButtonElement>("[data-sidebar-toggle]")!;
    toggle.setAttribute("aria-label", sidebarExpanded() ? "Hide sidebar" : "Show sidebar");
    toggle.setAttribute("aria-expanded", String(sidebarExpanded()));
    toggle.addEventListener("click", toggleSidebar);
    header.querySelector<HTMLElement>("[data-active-title]")!.textContent =
      metadata?.title ?? "New chat";
    const headerWorkspace = header.querySelector<HTMLButtonElement>(
      "[data-header-workspace]",
    )!;
    headerWorkspace.textContent = state.activeWorkspace
      ? `${state.activeWorkspace.name} · Change folder`
      : "Choose folder";
    headerWorkspace.disabled = isBusy;
    headerWorkspace.addEventListener("click", chooseWorkspace);
    header
      .querySelector<HTMLButtonElement>("[data-toggle-fullscreen]")!
      .addEventListener("click", () => void store.toggleFullscreen());

    const menuButton = header.querySelector<HTMLButtonElement>("[data-conversation-menu]")!;
    menuButton.disabled = (!metadata && !state.messages.length) || isBusy;
    menuButton.addEventListener("click", () => {
      actionsOpen = !actionsOpen;
      renderNow(store.getState());
    });
    const menu = header.querySelector<HTMLElement>("[data-action-menu]")!;
    if (actionsOpen && (metadata || state.messages.length)) {
      menu.classList.add("open");
      const change = button("Change folder", "menu-item");
      change.addEventListener("click", () => void store.changeActiveWorkspace());
      const rename = button("Rename", "menu-item");
      rename.dataset.rename = "";
      rename.addEventListener("click", () => {
        renameValue = metadata?.title ?? "New chat";
        renameOpen = true;
        actionsOpen = false;
        renderNow(store.getState());
        dialog.querySelector<HTMLInputElement>("[data-rename-input]")?.focus();
      });
      const remove = button(metadata ? "Delete" : "Close draft", "menu-item danger");
      remove.dataset.delete = "";
      remove.addEventListener("click", async () => {
        if (
          !window.confirm(
            metadata ? "Delete this conversation and stop its processes? Its history will be moved to Atlas trash." : "Close this draft and stop its processes? No conversation history has been saved.",
          )
        )
          return;
        actionsOpen = false;
        await store.deleteActive();
        composer.replaceDraft(store.getState().draftText);
        focusComposer();
      });
      menu.append(change);
      if(metadata) menu.append(rename);
      menu.append(remove);
    }

    notices.replaceChildren();
    const compactTask=state.tasks.find(task=>task.id==="conversation.compact");
    eventCompaction.update({sessionId:state.activeSessionId,view:state.eventCompaction??null,error:state.compactionInspectionError??null,
      busy:!compactTask || !!taskUnavailableReason(compactTask,state)});
    const retryTask = state.tasks.find(task => task.id === state.compactionFailure?.task?.id);
    compactionStatus.update({
      sessionId: state.activeSessionId, progress: state.compactionProgress, message: state.compactionMessage,
      failure: state.compactionFailure?.message ?? null,
      retryAvailable: !!retryTask,
      retryDisabled: !retryTask || !!taskUnavailableReason(retryTask, state),
    });
    if (state.contextStatus && !state.contextStatus.available && !state.compactionProgress && !state.compactionMessage && !state.compactionFailure) {
      const status = document.createElement("p"); status.className = "memory-status"; status.setAttribute("role", "status");
      status.textContent = state.contextStatus.message;
      notices.append(status);
    }
    if (state.pendingApproval) {
      const approval = document.createElement("section");
      approval.className = "approval-card";
      approval.dataset.approvalId = state.pendingApproval.id;
      approval.setAttribute("role", "alertdialog");
      approval.setAttribute("aria-label", `Allow ${state.pendingApproval.tool}?`);
      const title = document.createElement("strong");
      title.textContent = `Allow ${state.pendingApproval.tool}?`;
      const reason = document.createElement("p");
      reason.textContent = state.pendingApproval.reason;
      const argumentsText = document.createElement("code");
      argumentsText.textContent = state.pendingApproval.arguments;
      const actions = document.createElement("div");
      actions.className = "approval-actions";
      const deny = button("Deny", "secondary-button");
      deny.dataset.denyApproval = "";
      deny.addEventListener("click", () => void store.resolveToolApproval(false));
      const allow = button("Allow once", "primary-button");
      allow.dataset.allowApproval = "";
      allow.addEventListener("click", () => void store.resolveToolApproval(true));
      actions.append(deny, allow);
      approval.append(title, reason, argumentsText, actions);
      notices.append(approval);
    }
    if (state.errorMessage && state.errorMessage !== state.compactionFailure?.message) {
      const error = document.createElement("div");
      error.className = "error-notice";
      error.setAttribute("role", "alert");
      error.textContent = state.errorMessage;
      notices.append(error);
    } else if (state.status === "loading" || (isStreaming && !state.compactionProgress)) {
      const status = document.createElement("div");
      status.className = "status-notice";
      status.setAttribute("role", "status");
      status.textContent = isStreaming ? "Atlas is responding…" : "Loading conversation…";
      notices.append(status);

    }

    const focusedAgentControl = state.screen === "chat" && document.activeElement instanceof HTMLElement &&
      agentRuns.element.contains(document.activeElement) ? document.activeElement : null;
    messages.replaceChildren();
    if (state.messages.length === 0) {
      const welcome = document.createElement("div");
      welcome.className = "welcome";
      const eyebrow = document.createElement("span");
      eyebrow.textContent = state.activeWorkspace
        ? "Ready to help"
        : "Starting folder unavailable";
      const heading = document.createElement("h2");
      heading.textContent = state.activeWorkspace
        ? "How can I help?"
        : "Atlas needs a starting folder";
      const copy = document.createElement("p");
      copy.textContent = state.activeWorkspace
        ? "Atlas can chat, organize files, run commands, help with applications, and work on code."
        : "Check Settings or choose a folder before sending a message.";
      welcome.append(eyebrow, heading, copy);
      if (!state.activeWorkspace) {
        const choose = button("Choose folder", "primary-button folder-first-action");
        choose.dataset.chooseWorkspace = "";
        choose.addEventListener("click", chooseWorkspace);
        welcome.append(choose);
      }
      messages.append(welcome);
    } else {
      state.messages.forEach((message, index) => {
        if (state.memory && index === state.memory.compactedMessageCount) messages.append(oldMemoryDisclosure?.dataset.memoryCheckpoint === state.memory.checkpointId ? oldMemoryDisclosure : renderMemory(state.memory));
        const previousMessage = sameSession ? renderedState?.messages[index] : undefined;
        const previousActivity = previousMessage?.activity === message.activity &&
          previousMessage?.activityDurationMs === message.activityDurationMs
          ? oldMessageElements.item(index)?.querySelector<HTMLDetailsElement>(":scope > details[data-activity]") ?? undefined
          : undefined;
        const rendered = renderMessage(message, previousActivity);
        if (
          isStreaming &&
          index === state.messages.length - 1 - [...state.messages].reverse().findIndex(item => item.role === "assistant") &&
          message.role === "assistant" &&
          state.toolActivity.length
        ) {
          const current = renderCurrentTool(state.toolActivity, state.activeSessionId, oldCurrentTool);
          if (current) rendered.append(current);
        }
        messages.append(rendered);
      });
      messages.scrollTop = followBottom ? messages.scrollHeight : previousScroll;
    }

    mountInlineAgents();
    if (focusedAgentControl?.isConnected) focusedAgentControl.focus({preventScroll: true});
    for (const {output, top, left} of activityScrollPositions) {
      if (output.isConnected) { output.scrollTop = top; output.scrollLeft = left; }
    }
    if (focusedActivityElement?.isConnected) focusedActivityElement.focus({preventScroll: true});
    pickerCleanups.splice(0).forEach((cleanup) => cleanup());
    composer.modelHost.replaceChildren();
    composer.permissionHost.replaceChildren();
    composer.feedbackHost.replaceChildren();
    const selectedProvider = state.settings?.providers?.find(p => p.provider === state.settings?.provider);
    const hasModelAccess = state.settings && (state.settings.apiKeySource !== "missing" || selectedProvider?.allowKeyless);
    composer.contextMeter.element.hidden = !hasModelAccess;
    if (state.settings && hasModelAccess) {
      const label = document.createElement("div");
      const select = document.createElement("select");
      select.dataset.modelSelect = "";
      select.setAttribute("aria-label", "Model");
      const models: ModelInfo[] = state.availableModels.length
        ? state.availableModels
        : [{ id: state.settings.activeModel, name: state.settings.activeModel }];
      for (const model of models) {
        const option = document.createElement("option");
        option.value = model.id;
        option.textContent = model.name;
        select.append(option);
      }
      select.value = state.settings.activeModel;
      select.disabled =
        isBusy ||
        state.modelListStatus === "loading" ||
        state.settings.environmentOverrides.includes("model");
      select.addEventListener("change", () => void store.selectModel(select.value));
      const modelPicker = createComposerPicker(select);
      pickerCleanups.push(modelPicker.destroy);
      if (state.settings.provider) {
        const providerLabel = document.createElement("span"); providerLabel.className = "model-provider-label";
        providerLabel.dataset.modelProvider = ""; providerLabel.textContent = selectedProvider?.name ?? state.settings.provider;
        label.append(providerLabel);
      }
      label.append(modelPicker.element);
      composer.modelHost.append(label);
      const selectedModel = models.find((model) => model.id === state.settings?.activeModel);
      const configuredLimit = state.settings.modelLimits?.[state.settings.activeModel]?.contextWindow;
      const reading = state.settings.source && state.contextUsage?.source?.sourceId === state.settings.source.sourceId &&
        state.contextUsage.source.provider === state.settings.source.provider && state.contextUsage.model === state.settings.activeModel ? state.contextUsage : null;
      composer.contextMeter.update({
        maxTokens: configuredLimit ?? selectedModel?.contextWindow ?? null,
        usedTokens: reading?.totalTokens ?? null,
        inputTokens: reading?.inputTokens ?? null,
        outputTokens: reading?.outputTokens ?? null,
        loading: state.modelListStatus === "loading",
        provider: selectedProvider?.name ?? state.settings.provider ?? state.settings.source?.provider, model: state.settings.activeModel,
        inputTokenLimit: selectedModel?.inputTokenLimit,
      });
      const modelControlledByEnvironment =
        state.settings.environmentOverrides.includes("model");
      if (modelControlledByEnvironment || state.modelListStatus === "loading") {
        const status = document.createElement("span");
        status.className = "model-picker-status";
        status.dataset.modelStatus = "";
        status.textContent = modelControlledByEnvironment
          ? `Controlled by ${selectedProvider?.envPrefix ?? "DEEPSEEK"}_MODEL`
          : "Loading models…";
        composer.modelHost.append(status);
      }
      if (state.modelListErrorMessage) {
        const feedback = document.createElement("div");
        feedback.className = "model-picker-feedback";
        feedback.dataset.modelFeedback = "";
        const error = document.createElement("span");
        error.className = "model-picker-error";
        error.setAttribute("role", "alert");
        error.textContent = state.modelListErrorMessage;
        feedback.append(error);
        if (state.modelListRetryAvailable) {
          const retry = button("Retry", "model-picker-retry");
          retry.dataset.retryModels = "";
          retry.disabled = isBusy || state.modelListStatus === "loading";
          retry.addEventListener("click", () => void store.retryModels());
          feedback.append(retry);
        }
        composer.feedbackHost.append(feedback);
      }
    }
    const permissionLabel = document.createElement("div");
    const permissionSelect = document.createElement("select");
    permissionSelect.dataset.permissionSelect = "";
    permissionSelect.setAttribute("aria-label", "Tool access");
    for (const [value, label] of [
      ["ask", "Ask"],
      ["workspace", "Workspace"],
      ["fullAccess", "Full access"],
    ] as const) {
      const option = document.createElement("option");
      option.value = value;
      option.textContent = label;
      permissionSelect.append(option);
    }
    permissionSelect.value = state.activePermissionMode;
    permissionSelect.disabled = isBusy || state.permissionBusy;
    permissionSelect.addEventListener("change", () =>
      void store.selectPermissionMode(
        permissionSelect.value as import("./types").PermissionMode,
      ),
    );
    const accessPicker = createComposerPicker(permissionSelect);
    pickerCleanups.push(accessPicker.destroy);
    permissionLabel.append(accessPicker.element);
    composer.permissionHost.append(permissionLabel);
    if (state.activePermissionMode === "fullAccess") {
      const warning = document.createElement("span");
      warning.className = "permission-warning";
      warning.textContent = "No confirmations";
      composer.permissionHost.append(warning);
    }
    composer.updateState(state);
    if (focusedMemoryElement?.isConnected) focusedMemoryElement.focus();
    if (focusedPickerLabel) {
      const trigger = [...composer.element.querySelectorAll<HTMLButtonElement>(".composer-picker-trigger")]
        .find((candidate) => candidate.dataset.pickerLabel === focusedPickerLabel);
      trigger?.focus();
    }

    dialog.innerHTML = `<form method="dialog" class="dialog-card"><h2 id="rename-title">Rename conversation</h2><label for="rename-input">Title</label><input id="rename-input" autocomplete="off" data-rename-input /><div class="dialog-actions"><button type="button" class="secondary-button" data-cancel-rename>Cancel</button><button type="submit" class="primary-button" data-save-rename>Save</button></div></form>`;
    if (renameOpen) {
      if (!dialog.open) dialog.showModal();
      const renameInput = dialog.querySelector<HTMLInputElement>("[data-rename-input]")!;
      renameInput.value = renameValue;
      renameInput.addEventListener("input", () => {
        renameValue = renameInput.value;
      });
      dialog
        .querySelector<HTMLButtonElement>("[data-cancel-rename]")!
        .addEventListener("click", () => {
          renameOpen = false;
          if (dialog.open) dialog.close();
          renderNow(store.getState());
        });
      dialog.querySelector<HTMLFormElement>(".dialog-card")!.addEventListener(
        "submit",
        async (event) => {
          event.preventDefault();
          if (!renameValue.trim()) return renameInput.focus();
          await store.renameActive(renameValue);
          if (store.getState().status !== "error") {
            renameOpen = false;
            if (dialog.open) dialog.close();
          }
          renderNow(store.getState());
        },
      );
    } else {
      if (dialog.open) dialog.close();
    }
  };

  const patchStreaming = (previous: Readonly<ChatState>, state: Readonly<ChatState>): boolean => {
    if (previous.screen !== "chat" || state.screen !== "chat" ||
        previous.status !== "streaming" || state.status !== "streaming") return false;
    for (const key of Object.keys(previous) as Array<keyof ChatState>) {
      if (key !== "messages" && key !== "toolActivity" && previous[key] !== state[key]) return false;
    }
    if (previous.messages.length !== state.messages.length || !state.messages.length) return false;
    const lastIndex = state.messages.length - 1 - [...state.messages].reverse().findIndex(message => message.role === "assistant");
    if (lastIndex < 0 || previous.messages.some((message, index) => index !== lastIndex && message !== state.messages[index])) return false;
    const message = state.messages[lastIndex];
    if (message.role !== "assistant" || message.delivery !== "pending") return false;
    const article = messages.querySelectorAll<HTMLElement>(":scope > article[data-message-role]").item(lastIndex);
    const content = article?.querySelector<HTMLElement>(".message-content");
    if (!content) return false;
    const followBottom = messages.scrollHeight - messages.clientHeight - messages.scrollTop < 48;
    if (previous.messages !== state.messages) {
      if (message.content) renderMarkdown(content, message.content);
      else content.textContent = message.progressPreview || message.progressMessage || "Thinking…";
    }
    if (previous.toolActivity !== state.toolActivity) {
      const oldCurrent = article.querySelector<HTMLElement>("[data-current-tool]");
      const current = renderCurrentTool(state.toolActivity, state.activeSessionId, oldCurrent);
      if (current) {
        if (oldCurrent) oldCurrent.replaceWith(current);
        else content.after(current);
      } else oldCurrent?.remove();
    }
    if (followBottom) messages.scrollTop = messages.scrollHeight;
    return true;
  };

  let pendingFrame: number | null = null;
  let pendingState: Readonly<ChatState> | null = null;
  const scheduleFrame = (callback: FrameRequestCallback): number =>
    typeof requestAnimationFrame === "function" ? requestAnimationFrame(callback) : window.setTimeout(() => callback(0), 0);
  const cancelFrame = (id: number) => {
    if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(id);
    else window.clearTimeout(id);
  };
  const mountInlineAgents = () => {
    const articles = messages.querySelectorAll<HTMLElement>(':scope > article[data-message-role="assistant"]');
    const article = articles.item(articles.length - 1);
    if (article && agentRuns.element.parentElement !== article) article.append(agentRuns.element);
    else if (!article) agentRuns.element.remove();
  };
  const renderImmediate = (state: Readonly<ChatState>) => {
    agentRuns.update(state.screen === "chat" ? state.activeSessionId : null,
      agentRunsRevision(state), state.toolActivity.some(call => call.kind === "tool" && call.tool === "call_agent") ||
        state.messages.some(message => message.activity?.some(record => record.tool === "call_agent")),
      state.status === "streaming" && state.toolActivity.some(call => call.tool === "call_agent" &&
        ["requested", "waiting", "running"].includes(call.status)));
    const previous = renderedState;
    const sidebarOnly = previous && activeMetadata(previous) === activeMetadata(state) &&
      (Object.keys(previous) as Array<keyof ChatState>).every((key) =>
        key === "sessions" || key === "conversations" || key === "conversationGroups" || previous[key] === state[key]);
    if (sidebarOnly) {
      renderSidebar(state);
      renderedState = state;
      return;
    }
    if (!renderedState || !patchStreaming(renderedState, state)) renderNow(state);
    mountInlineAgents();
    renderedState = state;
  };
  const render = (state: Readonly<ChatState>) => {
    const previous = renderedState;
    const streamingPatch = previous?.screen === "chat" && state.screen === "chat" &&
      previous.status === "streaming" && state.status === "streaming" &&
      (Object.keys(previous) as Array<keyof ChatState>).every((key) =>
        key === "messages" || key === "toolActivity" || previous[key] === state[key]);
    if (streamingPatch) {
      pendingState = state;
      if (pendingFrame === null) pendingFrame = scheduleFrame(() => {
        const next = pendingState;
        pendingFrame = null;
        pendingState = null;
        if (next) renderImmediate(next);
      });
      return;
    }
    if (pendingFrame !== null) cancelFrame(pendingFrame);
    pendingFrame = null;
    pendingState = null;
    renderImmediate(state);
  };
  const onWindowKeydown = (event: KeyboardEvent) => {
    if (event.key !== "F11" || event.repeat) return;
    event.preventDefault();
    void store.toggleFullscreen();
  };
  window.addEventListener("keydown", onWindowKeydown);
  const unsubscribe = store.subscribe(render);
  return () => {
    if (pendingFrame !== null) cancelFrame(pendingFrame);
    pickerCleanups.splice(0).forEach((cleanup) => cleanup());
    composer.destroy();
    agentRuns.destroy();
    window.removeEventListener("keydown", onWindowKeydown);
    unsubscribe();
    root.replaceChildren();
  };
}
