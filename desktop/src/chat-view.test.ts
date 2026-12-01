import { EmptySkillsApi } from "./skills-api.test-support";
import { taskFixtures } from "./task-fixtures.test-support";
import { afterEach, expect, test, vi } from "vitest";

import type { AtlasApi } from "./atlas-api";
import { ChatStore } from "./chat-state";
import { mountChat } from "./chat-view";
import type {
  ActivityRecord,
  ModelInfo,
  Conversation,
  ConversationAskResult,
  ConversationMetadata,
  SaveSettingsInput,
  SettingsView,
  ChatEvent,
  PermissionMode,
} from "./types";

const workspace = { path: "/work/atlas", name: "atlas" };
const automaticWorkspace = { path: "/home/user/Atlas", name: "Atlas" };
const settings: SettingsView = {
  apiKeySource: "missing",
  baseUrl: "https://api.deepseek.com",
  model: "deepseek-flash",
  activeModel: "deepseek-flash",
  historyLimit: 40,
  defaultWorkspace: automaticWorkspace,
  defaultWorkspaceAutomatic: true,
  defaultWorkspaceError: null,
  defaultPermissionMode: "ask",
  environmentOverrides: [],
};

if (!("showModal" in HTMLDialogElement.prototype)) {
  Object.defineProperty(HTMLDialogElement.prototype, "showModal", {
    configurable: true,
    value(this: HTMLDialogElement) {
      this.setAttribute("open", "");
    },
  });
}

if (!("close" in HTMLDialogElement.prototype)) {
  Object.defineProperty(HTMLDialogElement.prototype, "close", {
    configurable: true,
    value(this: HTMLDialogElement) {
      this.removeAttribute("open");
      this.dispatchEvent(new Event("close"));
    },
  });
}

const metadata: ConversationMetadata = {
  id: "00000000-0000-4000-8000-000000000001",
  title: "Atlas runtime",
  titleAttempted: true,
  createdAt: "2026-10-04T10:00:00Z",
  updatedAt: "2026-10-04T10:00:01Z",
  messageCount: 2,
  workspace,
  permissionMode: "ask",
};

const conversation = (title = metadata.title): Conversation => ({
  metadata: { ...metadata, title },
  messages: [
    { role: "user", content: "How does it work?", createdAt: metadata.createdAt },
    { role: "assistant", content: "Through the runtime.", createdAt: metadata.updatedAt },
  ],
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

class ViewApi extends EmptySkillsApi implements AtlasApi {
  listMcpConnections = async () => [];
  connectMcpServer = async (_server: string) => {};
  disconnectMcpServer = async (_server: string) => {};
  cancelMcpConnection = async (_server: string) => {};
  async listTasks() { return taskFixtures; }
  async runTask(taskId: string, _args: Record<string, unknown>, id: string | null, onEvent: (event: ChatEvent) => void): Promise<import("./types").TaskResult> {
    return {taskId, outcome: {kind: "compaction", result: await this.compactConversation(id!, onEvent)}};
  }
  async cancelCompaction(): Promise<void> {}
  async compactConversation(_id: string, _onEvent: (event: import("./types").ChatEvent) => void): Promise<import("./types").CompactionResult> { return { memory: null, message: "No older messages" }; }
  list = Promise.resolve<ConversationMetadata[]>([]);
  load = async (_id: string) => conversation();
  askImpl = async (
    _prompt: string,
    _id: string | null,
    _workspacePath: string | null,
    onDelta: (text: string) => void,
  ): Promise<ConversationAskResult> => {
    onDelta("Done");
    return { answer: "Done", metadata, created: true };
  };
  renameImpl = async (_id: string, title: string) => ({ ...metadata, title });
  deleteImpl = async (_id: string) => {};
  askCount = 0;
  loadCount = 0;
  settings = settings;
  availableModels: ModelInfo[] = [
    { id: "deepseek-flash", name: "DeepSeek Flash" },
    { id: "deepseek-v4-pro", name: "DeepSeek V4 Pro" },
  ];
  savedSettings: SaveSettingsInput[] = [];
  selectedModels: string[] = [];
  loadSettingsImpl = async () => this.settings;
  chosenWorkspace: string | null = workspace.path;
  fullscreenCalls = 0;
  eventSink: ((event: ChatEvent) => void) | null = null;
  approvalResolutions: Array<{ id: string; allow: boolean }> = [];
  approvalCancellations = 0;

  listConversations() {
    return this.list;
  }

  loadConversation(id: string) {
    this.loadCount += 1;
    return this.load(id);
  }

  ask(
    prompt: string,
    id: string | null,
    workspacePath: string | null,
    _permissionMode: PermissionMode,
    onEvent: (event: ChatEvent) => void,
  ) {
    this.askCount += 1;
    this.eventSink = onEvent;
    return this.askImpl(prompt, id, workspacePath, (text) =>
      onEvent({ event: "delta", data: { content: text } }),
    );
  }

  renameConversation(id: string, title: string) {
    return this.renameImpl(id, title);
  }

  deleteConversation(id: string) {
    return this.deleteImpl(id);
  }

  async loadSettings() {
    return this.loadSettingsImpl();
  }

  async saveSettings(input: SaveSettingsInput) {
    this.savedSettings.push(input);
    this.settings = { ...this.settings, model: input.model, activeModel: input.model };
    return this.settings;
  }

  async listModels() {
    return this.availableModels;
  }

  async setModel(model: string) {
    this.selectedModels.push(model);
    this.settings = { ...this.settings, model, activeModel: model };
    return this.settings;
  }

  async chooseWorkspace() {
    return this.chosenWorkspace;
  }

  async validateWorkspace(path: string) {
    return { path, name: path.split("/").at(-1) ?? path };
  }

  async assignConversationWorkspace(id: string, path: string) {
    return { ...metadata, id, workspace: await this.validateWorkspace(path) };
  }

  async setConversationPermissionMode(id: string, permissionMode: PermissionMode) {
    return { ...metadata, id, permissionMode };
  }

  async resolveToolApproval(id: string, allow: boolean) {
    this.approvalResolutions.push({ id, allow });
  }

  async cancelToolApprovals() {
    this.approvalCancellations += 1;
  }

  async toggleFullscreen() {
    this.fullscreenCalls += 1;
    return this.fullscreenCalls % 2 === 1;
  }
}

const mountedViews: Array<() => void> = [];

function setup(api = new ViewApi()) {
  const root = document.createElement("div");
  document.body.replaceChildren(root);
  const store = new ChatStore(api);
  const unmount = mountChat(root, store);
  mountedViews.push(unmount);
  return { api, root, store, unmount };
}

function click(root: HTMLElement, selector: string) {
  const element = root.querySelector<HTMLButtonElement>(selector);
  expect(element, selector).not.toBeNull();
  element!.click();
}

function composer(root: HTMLElement) {
  return root.querySelector<HTMLTextAreaElement>("[data-composer]")!;
}

test("composer permission picker shows all modes and warns for full access", async () => {
  const { root, store } = setup();
  await store.initialize();

  let select = root.querySelector<HTMLSelectElement>("[data-permission-select]")!;
  expect([...select.options].map((option) => option.textContent)).toEqual([
    "Ask",
    "Workspace",
    "Full access",
  ]);
  select.value = "fullAccess";
  select.dispatchEvent(new Event("change", { bubbles: true }));
  await Promise.resolve();
  select = root.querySelector<HTMLSelectElement>("[data-permission-select]")!;
  expect(select.value).toBe("fullAccess");
  expect(root.textContent).toContain("No confirmations");
});

test("approval card exposes keyboard buttons and sends the selected decision", async () => {
  const { api, root, store } = setup();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  await store.initialize();
  store.setDraft("delete note");
  const sending = store.send();
  await Promise.resolve();

  api.eventSink!({
    event: "approvalRequested",
    data: {
      sequence: 0,
      request: {
        id: "approval-1",
        tool: "delete_file",
        arguments: '{"path":"note.txt"}',
        reason: "deletes or overwrites data",
      },
    },
  });
  expect(root.querySelector("[role=alertdialog]")?.textContent).toContain(
    "Allow delete_file?",
  );
  click(root, "[data-deny-approval]");
  await Promise.resolve();
  expect(api.approvalResolutions).toEqual([{ id: "approval-1", allow: false }]);

  pending.resolve({ answer: "Denied", metadata, created: true });
  await sending;
});

test("saved assistant activity renders as an accessible expandable timeline", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  api.load = async () => ({
    ...conversation(),
    activities: [
      {
        turnId: "turn-1",
        assistantMessageIndex: 1,
        durationMs: 72_000,
        records: [
          {
            sequence: 0,
            kind: "status",
            tool: null,
            arguments: null,
            outcome: null,
            summary: "Thinking",
            details: null,
            createdAt: metadata.createdAt,
          },
          {
            sequence: 1,
            kind: "toolResult",
            tool: "search_files",
            arguments: '{"query":"ToolEvent"}',
            outcome: "succeeded",
            summary: "Search succeeded",
            details: "Found 14 matches",
            createdAt: metadata.updatedAt,
          },
          {
            sequence: 2,
            kind: "toolResult",
            tool: "read_file",
            arguments: null,
            outcome: "failed",
            summary: "Read failed",
            details: "File missing",
            createdAt: metadata.updatedAt,
          },
          {
            sequence: 3,
            kind: "toolResult",
            tool: "delete_file",
            arguments: null,
            outcome: "denied",
            summary: "Delete denied",
            details: null,
            createdAt: metadata.updatedAt,
          },
          {
            sequence: 4,
            kind: "toolResult",
            tool: "capture_screen",
            arguments: null,
            outcome: "succeeded",
            summary: "Captured primary display (1920x1080)",
            details: null,
            createdAt: metadata.updatedAt,
          },
        ],
      },
    ],
  });
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(metadata.id);

  const disclosure = root.querySelector<HTMLDetailsElement>("[data-activity]")!;
  const assistant = disclosure.closest<HTMLElement>("[data-message-role='assistant']")!;
  const content = assistant.querySelector<HTMLElement>(".message-content")!;
  expect(disclosure.open).toBe(false);
  expect(
    [...assistant.children].indexOf(disclosure),
  ).toBeLessThan([...assistant.children].indexOf(content));
  expect(disclosure.querySelector("summary")?.textContent).toContain("Activity");
  expect(disclosure.querySelector("summary")?.textContent).toContain(
    "Worked for 1m 12s",
  );
  expect(disclosure.textContent).toContain("Thinking");
  expect(disclosure.textContent).toContain("Succeeded");
  expect(disclosure.textContent).toContain("Failed");
  expect(disclosure.textContent).toContain("Denied");
  expect(disclosure.querySelector("pre")?.textContent).toContain("ToolEvent");
  expect(disclosure.textContent).not.toContain("base64");
  expect(disclosure.getAttribute("aria-label")).toBe("Atlas activity");
});

test("current tool has a status region while approvals stay prominent", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = async () => pending.promise;
  const { root, store } = setup(api);
  await store.initialize();
  await store.chooseWorkspaceForDraft();
  store.setDraft("search");
  const sending = store.send();
  await flush();

  api.eventSink!({ event: "runtimeStatus", data: { status: "thinking" } });
  api.eventSink!({
    event: "toolRequested",
    data: { sequence: 0, tool: "search_files", arguments: '{"query":"x"}' },
  });
  api.eventSink!({
    event: "approvalRequested",
    data: {
      sequence: 0,
      request: {
        id: "approval-live",
        tool: "search_files",
        arguments: '{"query":"x"}',
        reason: "reads sensitive data",
      },
    },
  });

  expect(root.querySelector("[data-current-tool] [role='status']")?.textContent).toBe("Waiting for approval");
  expect(root.querySelector("[data-live-activity]")).toBeNull();
  const waitingDisclosure = root.querySelector<HTMLElement>(
    "[data-current-tool]",
  );
  expect(waitingDisclosure?.textContent).toContain("Waiting");
  expect(waitingDisclosure?.querySelector("pre")?.textContent).toContain(
    '"query":"x"',
  );
  expect(root.querySelector("[role='alertdialog']")?.textContent).toContain(
    "Allow search_files?",
  );
  api.eventSink!({
    event: "toolStarted",
    data: { sequence: 0, tool: "search_files" },
  });
  api.eventSink!({
    event: "toolFinished",
    data: {
      sequence: 0,
      tool: "search_files",
      success: true,
      summary: "Search completed",
      details: "Found 3 matches",
    },
  });
  await flushStreaming();
  const finishedDisclosure = root.querySelector<HTMLElement>(
    "[data-current-tool]",
  );
  expect(finishedDisclosure).toBeNull();
  pending.resolve({ answer: "done", metadata, created: true, activities: [] });
  await sending;
});

function typeRawText(input: HTMLTextAreaElement, text: string) {
  for (const character of text) {
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? start;
    input.setRangeText(character, start, end, "end");
    input.dispatchEvent(
      new InputEvent("input", {
        bubbles: true,
        data: character,
        inputType: "insertText",
      }),
    );
  }
}

test("chat model picker shows discovered models and saves the selection", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  const { root, store } = setup(api);
  await store.initialize();

  const picker = root.querySelector<HTMLSelectElement>("[data-model-select]");
  expect(picker).not.toBeNull();
  expect([...picker!.options].map((option) => option.textContent)).toEqual([
    "DeepSeek Flash",
    "DeepSeek V4 Pro",
  ]);
  expect(picker!.getAttribute("aria-label")).toBe("Model");
  expect(picker!.parentElement?.firstChild).toBe(picker);

  picker!.value = "deepseek-v4-pro";
  picker!.dispatchEvent(new Event("change", { bubbles: true }));
  await new Promise((resolve) => setTimeout(resolve, 0));

  expect(api.selectedModels).toEqual(["deepseek-v4-pro"]);
  expect(store.getState().settings?.model).toBe("deepseek-v4-pro");
});

test("chat composer explains when the model is locked by the environment", async () => {
  const api = new ViewApi();
  api.settings = {
    ...settings,
    apiKeySource: "environment",
    environmentOverrides: ["apiKey", "model"],
  };
  const { root, store } = setup(api);
  await store.initialize();

  const picker = root.querySelector<HTMLSelectElement>("[data-model-select]");
  expect(picker?.disabled).toBe(true);
  expect(root.querySelector("[data-model-status]")?.textContent).toBe(
    "Controlled by DEEPSEEK_MODEL",
  );
});

test("chat composer shows model loading without turning it into an error", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  const pending = deferred<typeof api.availableModels>();
  api.listModels = () => pending.promise;
  const { root, store } = setup(api);
  const initializing = store.initialize();
  await flush();

  expect(root.querySelector("[data-model-status]")?.textContent).toBe(
    "Loading models…",
  );
  expect(root.querySelector("[data-model-feedback]")).toBeNull();

  pending.resolve(api.availableModels);
  await initializing;
});

test("model catalog errors render below the composer controls", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  api.listModels = async () => {
    throw new Error("A very long model catalog error that must wrap on narrow windows");
  };
  const { root, store } = setup(api);
  await store.initialize();

  const feedback = root.querySelector<HTMLElement>("[data-model-feedback]");
  expect(feedback?.textContent).toContain("A very long model catalog error");
  expect(feedback?.querySelector("[data-retry-models]")).not.toBeNull();
  expect(root.querySelector(".composer-box")?.contains(feedback!)).toBe(false);
});

test("model picker is integrated into the composer controls", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  const { root, store } = setup(api);
  await store.initialize();

  const controls = root.querySelector("[data-composer-controls]");
  expect(controls).not.toBeNull();
  expect(controls?.querySelector("[data-model-picker]")).not.toBeNull();
  expect(controls?.querySelector("[data-send]")).not.toBeNull();
});

test("chat controls stay disabled while a model selection is being saved", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  const pending = deferred<SettingsView>();
  api.setModel = async (model) => {
    api.selectedModels.push(model);
    return pending.promise;
  };
  const { root, store } = setup(api);
  await store.initialize();
  const picker = root.querySelector<HTMLSelectElement>("[data-model-select]")!;

  picker.value = "deepseek-v4-pro";
  picker.dispatchEvent(new Event("change", { bubbles: true }));

  expect(composer(root).disabled).toBe(false);
  expect(root.querySelector<HTMLButtonElement>("[data-send]")!.disabled).toBe(true);
  expect(root.querySelector<HTMLButtonElement>("[data-open-settings]")!.disabled).toBe(true);
  pending.resolve({
    ...api.settings,
    model: "deepseek-v4-pro",
    activeModel: "deepseek-v4-pro",
  });
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(store.getState().modelListStatus).toBe("idle");
});

function inputComposer(root: HTMLElement, value: string) {
  const input = composer(root);
  input.value = value;
  input.dispatchEvent(new Event("input", { bubbles: true }));
  return composer(root);
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
const flushStreaming = () => new Promise((resolve) => requestAnimationFrame(resolve));

let restoreMoveBefore: (() => void) | null = null;

function observeMoveBefore() {
  const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, "moveBefore");
  const moveBefore = vi.fn(function (
    this: Element,
    node: Node,
    child: Node | null,
  ) {
    this.insertBefore(node, child);
  });
  Object.defineProperty(Element.prototype, "moveBefore", {
    configurable: true,
    value: moveBefore,
  });
  restoreMoveBefore = () => {
    if (descriptor) Object.defineProperty(Element.prototype, "moveBefore", descriptor);
    else Reflect.deleteProperty(Element.prototype, "moveBefore");
  };
  return moveBefore;
}

afterEach(() => {
  for (const unmount of mountedViews.splice(0)) unmount();
  restoreMoveBefore?.();
  restoreMoveBefore = null;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.replaceChildren();
});

test("startup shows loading then saved conversations while keeping a draft", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationMetadata[]>();
  api.list = pending.promise;
  const { root, store } = setup(api);

  const initializing = store.initialize();
  expect(root.textContent).toContain("Loading conversations");
  expect(root.querySelector("[data-active-title]")?.textContent).toBe("New chat");
  pending.resolve([metadata]);
  await initializing;

  expect(root.textContent).toContain("Atlas runtime");
  expect(root.querySelector("[data-active-title]")?.textContent).toBe("New chat");
});

test("new chat clears locally without a backend create call", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const { root, store } = setup(api);
  await store.initialize();
  inputComposer(root, "unsaved text");

  click(root, "[data-new-chat]");

  expect(api.askCount).toBe(0);
  expect(api.loadCount).toBe(0);
  expect(composer(root).value).toBe("");
  expect(root.querySelector("[data-active-title]")?.textContent).toBe("New chat");
});

test("new chat and conversation selection replace the draft without replacing the composer", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  api.load = async () => conversation();
  const { root, store } = setup(api);
  await store.initialize();
  const input = inputComposer(root, "draft for next chat");
  const parent = input.parentElement;

  click(root, "[data-new-chat]");
  expect(composer(root)).toBe(input);
  expect(input.parentElement).toBe(parent);
  expect(input.value).toBe("");

  input.value = "draft kept while selecting";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  click(root, `[data-conversation-id="${metadata.id}"]`);
  await flush();

  expect(composer(root)).toBe(input);
  expect(input.parentElement).toBe(parent);
  expect(input.value).toBe("");
});

test("Settings round trip preserves the live draft", async () => {
  const { root, store } = setup();
  await store.initialize();
  const input = inputComposer(root, "tiếng Việt draft");
  const parent = input.parentElement;

  click(root, "[data-open-settings]");
  click(root, "[data-back-to-chat]");

  expect(composer(root)).toBe(input);
  expect(input.parentElement).toBe(parent);
  expect(input.value).toBe("tiếng Việt draft");
});

test("successful send clears the live draft", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = async () => pending.promise;
  const { root, store } = setup(api);
  await store.chooseWorkspaceForDraft();
  const input = inputComposer(root, "xin chào");
  const parent = input.parentElement;

  click(root, "[data-send]");
  await flush();

  expect(composer(root)).toBe(input);
  expect(input.parentElement).toBe(parent);
  expect(input.value).toBe("");

  pending.resolve({ answer: "Done", metadata, created: true });
  await flush();
  expect(input.value).toBe("");
});

test("failed send restores the live draft", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = async () => pending.promise;
  const { root, store } = setup(api);
  await store.chooseWorkspaceForDraft();
  const input = inputComposer(root, "xin chào");
  const parent = input.parentElement;

  click(root, "[data-send]");
  await flush();
  expect(input.value).toBe("");

  pending.reject(new Error("send failed"));
  await flush();
  expect(composer(root)).toBe(input);
  expect(input.parentElement).toBe(parent);
  expect(input.value).toBe("xin chào");
  expect(root.querySelector(".message-assistant .message-failure-reason")?.textContent)
    .toBe("Request failed: send failed");
  expect(root.querySelector(".message-user .message-failure-reason")).toBeNull();
  expect(root.querySelector<HTMLButtonElement>("[data-send]")!.disabled).toBe(false);
});

test("failed replies show the backend reason as text in their owning chat", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = async (_prompt, _id, _path, onDelta) => {
    onDelta("Partial answer");
    return pending.promise;
  };
  const { root, store } = setup(api);
  await store.initialize();
  const owner = store.getState().activeSessionId;
  inputComposer(root, "build the news app");
  const sending = store.send();
  await store.newChat();
  const reason = "Provider returned HTTP 429: <img src=x onerror=alert(1)>";
  pending.reject(new Error(reason));
  await sending;
  expect(root.textContent).not.toContain(reason);

  await store.selectSession(owner);
  const reply = root.querySelector(".message-assistant.delivery-failed")!;
  expect(reply.textContent).toContain("Partial answer");
  expect(reply.querySelector(".message-failed")?.textContent).toContain(reason);
  expect(reply.querySelector(".message-failed img")).toBeNull();
  expect(composer(root).value).toBe("build the news app");
});

test("failed send does not overwrite text entered while streaming", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = async () => pending.promise;
  const { root, store } = setup(api);
  await store.chooseWorkspaceForDraft();
  const input = inputComposer(root, "original request");

  click(root, "[data-send]");
  await flush();
  input.focus();
  input.value = "new draft typed during streaming";
  input.setSelectionRange(9, 9);
  input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  input.dispatchEvent(new Event("input", { bubbles: true }));
  pending.reject(new Error("send failed"));
  await flush();

  expect(input.value).toBe("new draft typed during streaming");
  expect(store.getState().draftText).toBe("new draft typed during streaming");
  expect(input.selectionStart).toBe(9);
  expect(document.activeElement).toBe(input);
});

test("conversation selection shows loading then its saved messages", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const pending = deferred<Conversation>();
  api.load = () => pending.promise;
  const { root, store } = setup(api);
  await store.initialize();

  click(root, `[data-conversation-id="${metadata.id}"]`);
  expect(root.textContent).toContain("Loading conversation");
  pending.resolve(conversation());
  await flush();

  expect(root.textContent).toContain("How does it work?");
  expect(root.textContent).toContain("Through the runtime.");
});

test("delayed conversation loading does not overwrite resumed composition", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const pending = deferred<Conversation>();
  api.load = () => pending.promise;
  const { root, store } = setup(api);
  await store.initialize();
  const input = composer(root);

  click(root, `[data-conversation-id="${metadata.id}"]`);
  input.value = "đang soạn tiếng Việt";
  input.setSelectionRange(8, 8);
  input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  input.dispatchEvent(new Event("input", { bubbles: true }));
  const valueSetter = vi.spyOn(HTMLTextAreaElement.prototype, "value", "set");
  pending.resolve(conversation());
  await flush();

  expect(input.value).toBe("đang soạn tiếng Việt");
  expect(input.selectionStart).toBe(8);
  expect(document.activeElement).toBe(input);
  expect(valueSetter).not.toHaveBeenCalled();
});

test("Enter sends while Shift Enter keeps a newline", async () => {
  const { api, root, store } = setup();
  await store.chooseWorkspaceForDraft();
  let input = inputComposer(root, "hello");

  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true }));
  expect(api.askCount).toBe(0);

  input = composer(root);
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  await flush();

  expect(api.askCount).toBe(1);
});

test("Enter confirms IME composition without sending", async () => {
  const { api, root } = setup();
  const input = inputComposer(root, "編集中");

  input.dispatchEvent(
    new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true }),
  );
  await flush();

  expect(api.askCount).toBe(0);
});

test("typing preserves the composer's caret position", async () => {
  const { root, store } = setup();
  await store.chooseWorkspaceForDraft();
  const input = composer(root);
  input.focus();
  input.value = "hello";
  input.setSelectionRange(3, 3);
  input.dispatchEvent(new Event("input", { bubbles: true }));

  const rendered = composer(root);
  expect(rendered.value).toBe("hello");
  expect(document.activeElement).toBe(rendered);
  expect(rendered.selectionStart).toBe(3);
  expect(rendered.selectionEnd).toBe(3);
});

test("composer node and parent stay mounted across every background render", async () => {
  observeMoveBefore();
  const api = new ViewApi();
  const listing = deferred<ConversationMetadata[]>();
  api.list = listing.promise;
  const { root, store } = setup(api);
  const initializing = store.initialize();
  await flush();
  const input = composer(root);
  const parent = input.parentElement;
  input.focus();
  input.value = "tiếng Việt";
  input.setSelectionRange(5, 5);
  input.dispatchEvent(new InputEvent("input", { bubbles: true, data: "ệ" }));
  const refocus = vi.spyOn(input, "focus");

  listing.resolve([metadata]);
  await initializing;

  expect(composer(root)).toBe(input);
  expect(input.parentElement).toBe(parent);
  expect(input.isConnected).toBe(true);
  expect(document.activeElement).toBe(input);
  expect(refocus).not.toHaveBeenCalled();
  expect(input.value).toBe("tiếng Việt");
  expect(input.selectionStart).toBe(5);
});

test("background render does not touch focused composer APIs", async () => {
  const moveBefore = observeMoveBefore();
  const api = new ViewApi();
  const listing = deferred<ConversationMetadata[]>();
  api.list = listing.promise;
  const { root, store } = setup(api);
  const initializing = store.initialize();
  const input = composer(root);
  input.focus();
  input.value = "tiếng Việt";
  input.dispatchEvent(new InputEvent("input", { bubbles: true, data: "ệ" }));
  const focus = vi.spyOn(input, "focus");
  const blur = vi.spyOn(input, "blur");
  const value = vi.spyOn(HTMLTextAreaElement.prototype, "value", "set");

  listing.resolve([metadata]);
  await initializing;

  expect(composer(root)).toBe(input);
  expect(focus).not.toHaveBeenCalled();
  expect(blur).not.toHaveBeenCalled();
  expect(value).not.toHaveBeenCalled();
  expect(moveBefore).not.toHaveBeenCalled();
});

test("composed first character survives initialization", async () => {
  const api = new ViewApi();
  const listing = deferred<ConversationMetadata[]>();
  api.list = listing.promise;
  const { root, store } = setup(api);
  const initializing = store.initialize();
  const input = composer(root);
  const parent = input.parentElement;
  input.focus();
  input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  input.value = "á";
  input.setSelectionRange(1, 1);
  input.dispatchEvent(new InputEvent("input", { bubbles: true, data: "á" }));

  listing.resolve([metadata]);
  await initializing;
  input.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "á" }));
  input.dispatchEvent(new InputEvent("input", { bubbles: true, data: "á" }));

  expect(composer(root)).toBe(input);
  expect(input.parentElement).toBe(parent);
  expect(document.activeElement).toBe(input);
  expect(input.value).toBe("á");
  expect(store.getState().draftText).toBe("á");
  expect(root.textContent).toContain("Atlas runtime");
});

test("composition end keeps the composer mounted for the final Vietnamese input", async () => {
  const { root, store } = setup();
  await store.chooseWorkspaceForDraft();
  const input = composer(root);
  input.focus();
  input.value = "a";
  input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  input.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "á" }));

  input.value = "á";
  input.dispatchEvent(new InputEvent("input", { bubbles: true, data: "á" }));

  expect(composer(root)).toBe(input);
  expect(input.value).toBe("á");
  expect(store.getState().draftText).toBe("á");
});

test("composer leaves raw Telex unchanged when the system IME is off", async () => {
  const { root, store } = setup();
  await store.chooseWorkspaceForDraft();
  const input = composer(root);
  input.focus();

  typeRawText(input, "tieengs vieetj");

  expect(input.value).toBe("tieengs vieetj");
  expect(store.getState().draftText).toBe("tieengs vieetj");
});

test("composer height follows its content", async () => {
  const measuredHeight = vi
    .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
    .mockReturnValue(28);
  const { root, store } = setup();
  await store.chooseWorkspaceForDraft();

  measuredHeight.mockReturnValue(96);
  let input = inputComposer(root, "first line\nsecond line\nthird line");
  expect(input.style.height).toBe("96px");

  measuredHeight.mockReturnValue(28);
  input = inputComposer(root, "short");
  expect(input.style.height).toBe("28px");
});

test("composer measures only after it is attached", () => {
  const measuredHeight = vi
    .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
    .mockImplementation(function (this: HTMLTextAreaElement) {
      return this.isConnected ? 28 : 0;
    });

  const { root } = setup();

  expect(measuredHeight).toHaveBeenCalled();
  expect(composer(root).style.height).toBe("28px");
});

test("hidden settings resize cannot collapse the composer", async () => {
  let measuredHeight = 28;
  vi.spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get").mockImplementation(
    () => measuredHeight,
  );
  const { root, store } = setup();
  await store.initialize();
  expect(composer(root).style.height).toBe("28px");

  click(root, "[data-open-settings]");
  measuredHeight = 0;
  window.dispatchEvent(new Event("resize"));
  expect(composer(root).style.height).toBe("28px");

  measuredHeight = 72;
  click(root, "[data-back-to-chat]");
  expect(composer(root).style.height).toBe("72px");
});

test("Settings replaces chat navigation with category pages and returns to the same draft", async () => {
  const {root,store} = setup();
  await store.initialize();
  const draft = inputComposer(root,"My draft stays here");
  const owner = store.getState().activeSessionId;
  click(root,"[data-open-settings]");
  const sidebar = root.querySelector<HTMLElement>("[data-sidebar]")!;
  expect(sidebar.querySelector("[data-conversation-list]")).toBeNull();
  expect([...sidebar.querySelectorAll("[data-settings-category]")].map(button=>button.textContent?.trim())).toEqual([
    "Models & providers","Compaction","MCP connections","Skills","Workspace","Permissions",
  ]);
  const key = root.querySelector<HTMLInputElement>("[data-settings-api-key]")!;
  key.value="private-unsaved-key";key.focus();key.dispatchEvent(new Event("input",{bubbles:true}));
  click(root,'[data-settings-category="workspace"]');
  expect(root.querySelector('[data-settings-section="workspace"]')?.hasAttribute("hidden")).toBe(false);
  expect(root.querySelector('[data-settings-section="models"]')?.hasAttribute("hidden")).toBe(true);
  click(root,'[data-settings-category="models"]');
  expect(root.querySelector("[data-settings-api-key]")).toBe(key);
  expect(key.value).toBe("private-unsaved-key");
  click(root,"[data-back-to-chat]");
  expect(store.getState().screen).toBe("chat");
  expect(store.getState().activeSessionId).toBe(owner);
  expect(composer(root)).toBe(draft);
  expect(draft.value).toBe("My draft stays here");
  click(root,"[data-open-settings]");
  expect(root.querySelector<HTMLInputElement>("[data-settings-api-key]")?.value).toBe("private-unsaved-key");
});

test("Settings navigation remains available when the chat sidebar was collapsed", async () => {
  const {root,store} = setup();
  await store.initialize();
  click(root,"[data-sidebar-toggle]");
  expect(root.querySelector(".atlas-shell")?.classList.contains("sidebar-collapsed")).toBe(true);
  store.openSettings();
  expect(root.querySelector(".atlas-shell")?.classList.contains("sidebar-collapsed")).toBe(false);
  expect(root.querySelector('[data-settings-category="connections"]')).not.toBeNull();
  click(root,"[data-back-to-chat]");
  expect(root.querySelector(".atlas-shell")?.classList.contains("sidebar-collapsed")).toBe(true);
});

test("composer recalculates its height when the window resizes", async () => {
  const measuredHeight = vi
    .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
    .mockReturnValue(28);
  const { root, store } = setup();
  await store.chooseWorkspaceForDraft();

  measuredHeight.mockReturnValue(72);
  window.dispatchEvent(new Event("resize"));

  expect(composer(root).style.height).toBe("72px");
});

test("streaming renders ordered assistant text and disables mutation controls", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = async (_prompt, _id, _workspace, onDelta) => {
    onDelta("Hello");
    onDelta(" desktop");
    return pending.promise;
  };
  const { root, store } = setup(api);
  await store.chooseWorkspaceForDraft();
  inputComposer(root, "hello");

  click(root, "[data-send]");
  await flushStreaming();

  expect(root.querySelector("[data-message-role='assistant']")?.textContent).toContain(
    "Hello desktop",
  );
  expect(composer(root).disabled).toBe(false);
  expect(root.querySelector<HTMLButtonElement>("[data-send]")!.disabled).toBe(false);
  expect(root.querySelector<HTMLButtonElement>("[data-send]")!.getAttribute("aria-label")).toBe("Stop response");
  expect(root.querySelector<HTMLButtonElement>("[data-new-chat]")?.disabled).toBe(false);
  pending.resolve({ answer: "Hello desktop", metadata, created: true });
  await flushStreaming();
  expect(composer(root).disabled).toBe(false);
});

test("streaming_deltas_update_the_answer_without_rebuilding_the_ui", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  let emit!: (text: string) => void;
  api.askImpl = async (_prompt, _id, _workspace, onDelta) => {
    emit = onDelta;
    return pending.promise;
  };
  const { root, store } = setup(api);
  await store.chooseWorkspaceForDraft();
  inputComposer(root, "hello");
  click(root, "[data-send]");
  await flushStreaming();
  const shell = root.querySelector(".atlas-shell");
  const streamingComposer = composer(root);

  emit("**Hello");
  emit("** responsive desktop");
  await flushStreaming();

  expect(root.querySelector(".atlas-shell")).toBe(shell);
  expect(composer(root)).toBe(streamingComposer);
  expect(root.querySelector("[data-message-role='assistant']")?.textContent).toContain(
    "Hello responsive desktop",
  );
  expect(root.querySelector("[data-message-role='assistant'] strong")?.textContent).toBe(
    "Hello",
  );
  pending.resolve({ answer: "Hello responsive desktop", metadata, created: true });
  await flushStreaming();
});

test("assistant_messages_render_markdown_while_user_messages_stay_literal", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  api.load = async () => ({
    metadata,
    messages: [
      { role: "user", content: "# Keep this literal", createdAt: metadata.createdAt },
      {
        role: "assistant",
        content: "## Result\n\n- First\n- **Second**\n\n```bash\necho atlas\n```",
        createdAt: metadata.updatedAt,
      },
    ],
  });
  const { root, store } = setup(api);
  await store.initialize();

  await store.selectConversation(metadata.id);

  const user = root.querySelector("[data-message-role='user']")!;
  const assistant = root.querySelector("[data-message-role='assistant']")!;
  expect(user.querySelector("h1")).toBeNull();
  expect(user.textContent).toContain("# Keep this literal");
  expect(assistant.querySelector("h2")?.textContent).toBe("Result");
  expect(assistant.querySelectorAll("li")).toHaveLength(2);
  expect(assistant.querySelector("strong")?.textContent).toBe("Second");
  expect(assistant.querySelector("pre code")?.textContent).toContain("echo atlas");
});

test("assistant_markdown_removes_unsafe_html_and_link_protocols", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  api.load = async () => ({
    metadata,
    messages: [
      {
        role: "assistant",
        content:
          "Safe [link](https://example.com) and [unsafe](javascript:alert(1)).\n\n<img src=x onerror=alert(1)><script>alert(1)</script>",
        createdAt: metadata.updatedAt,
      },
    ],
  });
  const { root, store } = setup(api);
  await store.initialize();

  await store.selectConversation(metadata.id);

  const assistant = root.querySelector("[data-message-role='assistant']")!;
  const links = assistant.querySelectorAll("a");
  expect(links).toHaveLength(2);
  expect(links[0].getAttribute("href")).toBe("https://example.com");
  expect(links[0].getAttribute("rel")).toBe("noopener noreferrer");
  expect(links[1].hasAttribute("href")).toBe(false);
  expect(assistant.querySelector("img")).toBeNull();
  expect(assistant.querySelector("script")).toBeNull();
});

test("rename keeps the dialog on failure and updates title on success", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(metadata.id);
  const showModal = vi
    .spyOn(HTMLDialogElement.prototype, "showModal")
    .mockImplementation(function (this: HTMLDialogElement) {
      this.setAttribute("open", "");
    });
  api.renameImpl = async () => {
    throw new Error("rename failed");
  };

  click(root, "[data-conversation-menu]");
  click(root, "[data-rename]");
  expect(showModal).toHaveBeenCalledOnce();
  const title = root.querySelector<HTMLInputElement>("[data-rename-input]")!;
  title.value = "  Renamed  ";
  title.dispatchEvent(new Event("input", { bubbles: true }));
  click(root, "[data-save-rename]");
  await flush();
  expect(root.querySelector("[role='dialog']")?.hasAttribute("open")).toBe(true);
  expect(root.textContent).toContain("rename failed");

  api.renameImpl = async (_id, value) => ({ ...metadata, title: value });
  click(root, "[data-save-rename]");
  await flush();
  expect(root.querySelector("[data-active-title]")?.textContent).toBe("Renamed");
});

test("rename closes through the dialog API and Escape does not reopen it", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(metadata.id);
  const showModal = vi
    .spyOn(HTMLDialogElement.prototype, "showModal")
    .mockImplementation(function (this: HTMLDialogElement) {
      this.setAttribute("open", "");
    });
  const close = vi
    .spyOn(HTMLDialogElement.prototype, "close")
    .mockImplementation(function (this: HTMLDialogElement) {
      this.removeAttribute("open");
      this.dispatchEvent(new Event("close"));
    });

  click(root, "[data-conversation-menu]");
  click(root, "[data-rename]");
  const dialog = root.querySelector<HTMLDialogElement>("[role='dialog']")!;
  dialog.removeAttribute("open");
  dialog.dispatchEvent(new Event("close"));
  click(root, "[data-sidebar-toggle]");

  expect(showModal).toHaveBeenCalledTimes(1);

  click(root, "[data-conversation-menu]");
  click(root, "[data-rename]");
  click(root, "[data-cancel-rename]");
  expect(close).toHaveBeenCalledOnce();
});

test("sidebar deletion targets an unopened conversation without changing the current chat", async () => {
  const other = { ...metadata, id: "00000000-0000-4000-8000-000000000002", title: "Other chat" };
  const api = new ViewApi();
  api.list = Promise.resolve([metadata, other]);
  const deleting = deferred<void>();
  api.deleteImpl = vi.fn(() => deleting.promise);
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(metadata.id);
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  const selector = `[data-delete-conversation="${other.id}"]`;
  const remove = root.querySelector<HTMLButtonElement>(selector);
  expect(remove?.getAttribute("aria-label")).toBe("Delete conversation: Other chat");
  expect(remove?.closest("button button")).toBeNull();
  click(root, selector);
  expect(api.deleteImpl).not.toHaveBeenCalled();
  confirm.mockReturnValue(true);
  click(root, selector);
  expect(api.deleteImpl).toHaveBeenCalledExactlyOnceWith(other.id);
  await store.newChat();
  store.setDraft("Keep this draft");
  deleting.resolve();
  await flush();
  expect(store.getState().draftText).toBe("Keep this draft");
  expect(store.getState().conversations.map(item => item.id)).toEqual([metadata.id]);
  expect(api.loadCount).toBe(1);
});

test("sidebar deletion of a loaded inactive chat preserves the active conversation", async () => {
  const other = { ...metadata, id: "00000000-0000-4000-8000-000000000002", title: "Other chat" };
  const api = new ViewApi();
  api.list = Promise.resolve([metadata, other]);
  api.load = async id => ({ ...conversation(), metadata: id === other.id ? other : metadata });
  api.deleteImpl = vi.fn(async () => {});
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(other.id);
  await store.selectConversation(metadata.id);
  vi.spyOn(window, "confirm").mockReturnValue(true);
  click(root, `[data-delete-conversation="${other.id}"]`);
  await flush();
  expect(api.deleteImpl).toHaveBeenCalledExactlyOnceWith(other.id);
  expect(store.getState().activeConversationId).toBe(metadata.id);
  expect(store.getState().messages.at(-1)?.content).toBe("Through the runtime.");
});

test("sidebar deletion keeps a conversation on failure and permits retry", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  api.deleteImpl = vi.fn(async () => { throw new Error("Cannot delete chat"); });
  const { root, store } = setup(api);
  await store.initialize();
  vi.spyOn(window, "confirm").mockReturnValue(true);
  const selector = `[data-delete-conversation="${metadata.id}"]`;
  click(root, selector);
  await flush();
  expect(store.getState().conversations).toEqual([metadata]);
  expect(store.getState().errorMessage).toBe("Cannot delete chat");
  api.deleteImpl = vi.fn(async () => {});
  click(root, selector);
  await flush();
  expect(store.getState().conversations).toEqual([]);
});

test("sidebar deletion is disabled for a running conversation", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const answer = deferred<ConversationAskResult>();
  api.askImpl = () => answer.promise;
  api.deleteImpl = vi.fn(async () => {});
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(metadata.id);
  store.setDraft("Continue");
  const sending = store.send();
  await flush();
  expect(root.querySelector<HTMLButtonElement>(`[data-delete-conversation="${metadata.id}"]`)?.disabled).toBe(true);
  await store.deleteConversation(metadata.id);
  expect(api.deleteImpl).not.toHaveBeenCalled();
  answer.resolve({ answer: "Done", metadata, created: false });
  await sending;
});

test("sidebar can close an inactive draft without clearing the current draft", async () => {
  const { root, store, api } = setup();
  await store.initialize();
  store.setDraft("Old draft");
  const owner = store.getState().activeSessionId;
  await store.newChat();
  store.setDraft("Current draft");
  api.deleteImpl = vi.fn(async () => {});
  vi.spyOn(window, "confirm").mockReturnValue(true);
  click(root, `[data-delete-session="${owner}"]`);
  await flush();
  expect(store.getState().sessions.some(session => session.id === owner)).toBe(false);
  expect(store.getState().draftText).toBe("Current draft");
  expect(api.deleteImpl).not.toHaveBeenCalled();
});

test("delete requires confirmation and returns the active view to a draft", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(metadata.id);
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);

  click(root, "[data-conversation-menu]");
  click(root, "[data-delete]");
  expect(root.querySelector("[data-active-title]")?.textContent).toBe("Atlas runtime");

  confirm.mockReturnValue(true);
  click(root, "[data-delete]");
  await flush();
  expect(root.querySelector("[data-active-title]")?.textContent).toBe("New chat");
  expect(root.querySelectorAll("[data-conversation-id]")).toHaveLength(0);
});

test("mobile sidebar toggle and composer focus remain keyboard accessible", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true }));
  const { root } = setup();
  const toggle = root.querySelector<HTMLButtonElement>("[data-sidebar-toggle]")!;
  expect(toggle.getAttribute("aria-expanded")).toBe("false");

  toggle.click();
  expect(root.querySelector("[data-sidebar]")?.classList.contains("open")).toBe(true);
  expect(root.querySelector("[data-sidebar-toggle]")?.getAttribute("aria-expanded")).toBe("true");

  click(root, "[data-new-chat]");
  await flush();
  expect(document.activeElement).toBe(composer(root));
});

test("desktop sidebar toggle collapses and restores the sidebar", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: false }));
  const { root } = setup();

  expect(root.querySelector(".atlas-shell")?.classList.contains("sidebar-collapsed")).toBe(
    false,
  );
  expect(root.querySelector("[data-sidebar-toggle]")?.getAttribute("aria-expanded")).toBe(
    "true",
  );

  click(root, "[data-sidebar-toggle]");
  expect(root.querySelector(".atlas-shell")?.classList.contains("sidebar-collapsed")).toBe(
    true,
  );
  expect(root.querySelector("[data-sidebar-toggle]")?.getAttribute("aria-expanded")).toBe(
    "false",
  );
  expect(root.querySelector("[data-sidebar-toggle]")?.getAttribute("aria-label")).toBe(
    "Show sidebar",
  );

  click(root, "[data-sidebar-toggle]");
  expect(root.querySelector(".atlas-shell")?.classList.contains("sidebar-collapsed")).toBe(
    false,
  );
});

test("fullscreen_control_and_f11_toggle_the_native_window", async () => {
  const { api, root } = setup();

  click(root, "[data-toggle-fullscreen]");
  await flush();
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "F11", bubbles: true }));
  await flush();

  expect(api.fullscreenCalls).toBe(2);
  expect(
    root.querySelector("[data-toggle-fullscreen]")?.getAttribute("aria-label"),
  ).toBe("Toggle fullscreen");
});

test("hostile titles and messages render only as literal text", async () => {
  const api = new ViewApi();
  const hostile = "<img src=x onerror='window.hacked=true'>";
  const unsafeMetadata = { ...metadata, title: hostile };
  api.list = Promise.resolve([unsafeMetadata]);
  api.load = async () => ({
    metadata: unsafeMetadata,
    messages: [
      { role: "user", content: hostile, createdAt: metadata.createdAt },
      { role: "assistant", content: hostile, createdAt: metadata.updatedAt },
    ],
  });
  const { root, store } = setup(api);
  await store.initialize();
  await store.selectConversation(metadata.id);

  expect(root.textContent).toContain(hostile);
  expect(root.querySelectorAll("img")).toHaveLength(1);
  expect(root.querySelector("img:not(.brand-mark)")).toBeNull();
});

test("a failed conversation list can be retried from the sidebar", async () => {
  const api = new ViewApi();
  api.list = Promise.reject(new Error("list failed"));
  const { root, store } = setup(api);
  await store.initialize();

  expect(root.textContent).toContain("list failed");
  api.list = Promise.resolve([metadata]);
  click(root, "[data-retry-list]");
  await flush();

  expect(root.textContent).toContain("Atlas runtime");
});

test("a failed settings load is visible and can be retried", async () => {
  const api = new ViewApi();
  api.loadSettingsImpl = async () => {
    throw new Error("settings failed");
  };
  const { root, store } = setup(api);
  await store.initialize();

  expect(root.querySelector("[role='alert']")?.textContent).toContain("settings failed");
  expect(root.querySelector<HTMLButtonElement>("[data-open-settings]")?.disabled).toBe(true);

  api.loadSettingsImpl = async () => settings;
  click(root, "[data-retry-settings]");
  await flush();

  expect(root.querySelector("[data-retry-settings]")).toBeNull();
  expect(root.querySelector<HTMLButtonElement>("[data-open-settings]")?.disabled).toBe(false);
});

test("renders a ready general assistant with an optional starting folder action", async () => {
  const api = new ViewApi();
  const other = {
    ...metadata,
    id: "00000000-0000-4000-8000-000000000002",
    title: "Other workspace",
    workspace: { path: "/work/other", name: "other" },
  };
  api.list = Promise.resolve([metadata, other]);
  const { root, store } = setup(api);
  await store.initialize();

  expect(root.textContent).toContain("Computer assistant");
  expect(root.textContent).toContain("How can I help?");
  expect(root.querySelector("[aria-label='Active workspace']")).not.toBeNull();
  expect(root.querySelector("[data-workspace-action]")).not.toBeNull();
  expect(root.querySelector("[data-open-settings]")?.textContent).toContain("Settings");
  expect(root.textContent).toContain("Atlas");
  expect(root.textContent).toContain("other");
  expect(composer(root).disabled).toBe(false);
  expect(root.querySelector("[data-composer-note]")?.textContent).toContain("starting folder");
  expect(root.querySelector("[data-composer-note]")?.textContent).toContain("other locations");

  await store.selectConversation(metadata.id);
  expect(root.textContent).toContain("/work/atlas");
});

test("cancelled and successful folder choices preserve composer focus", async () => {
  const api = new ViewApi();
  api.chosenWorkspace = null;
  const { root } = setup(api);
  click(root, "[data-choose-workspace]");
  await flush();
  expect(document.activeElement).toBe(composer(root));

  api.chosenWorkspace = workspace.path;
  click(root, "[data-choose-workspace]");
  await flush();
  expect(document.activeElement).toBe(composer(root));
  expect(root.textContent).toContain("/work/atlas");
});

test("mobile sidebar contains workspace and Settings controls", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true }));
  const { root } = setup();
  click(root, "[data-sidebar-toggle]");

  const sidebar = root.querySelector("[data-sidebar]")!;
  expect(sidebar.classList.contains("open")).toBe(true);
  expect(sidebar.querySelector("[data-workspace-action]")).not.toBeNull();
  expect(sidebar.querySelector("[data-open-settings]")).not.toBeNull();
});

test("composition survives async renders and preserves Vietnamese text and caret", async () => {
  const api = new ViewApi();
  const listing = deferred<ConversationMetadata[]>();
  api.list = listing.promise;
  const { root, store } = setup(api);
  await store.chooseWorkspaceForDraft();
  const original = composer(root);
  original.focus();
  original.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  original.value = "tiếng Việt";
  original.setSelectionRange(5, 5);
  original.dispatchEvent(new InputEvent("input", { bubbles: true, data: "ệ" }));

  const initializing = store.initialize();
  listing.resolve([metadata]);
  await initializing;
  expect(composer(root)).toBe(original);
  expect(original.value).toBe("tiếng Việt");

  original.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
  original.dispatchEvent(new InputEvent("input", { bubbles: true, data: "ệ" }));
  const rendered = composer(root);
  expect(rendered).toBe(original);
  expect(rendered.value).toBe("tiếng Việt");
  expect(store.getState().draftText).toBe("tiếng Việt");
  expect(rendered.selectionStart).toBe(5);
  expect(document.activeElement).toBe(rendered);
  expect(root.textContent).toContain("Atlas runtime");
});

test("Enter and key code 229 never send during composition", async () => {
  const { api, root, store } = setup();
  await store.chooseWorkspaceForDraft();
  const input = inputComposer(root, "đang gõ");
  input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  input.dispatchEvent(
    new KeyboardEvent("keydown", {
      key: "Enter",
      isComposing: true,
      keyCode: 229,
      bubbles: true,
    }),
  );
  await flush();
  expect(api.askCount).toBe(0);
});

test("navigation remains available and a local running chat can be reopened", async () => {
  const { api, root, store } = setup();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  await store.initialize();
  inputComposer(root, "work in background");
  click(root, "[data-send]");
  await flush();
  const owner = store.getState().activeSessionId;
  expect(root.querySelector<HTMLButtonElement>("[data-new-chat]")!.disabled).toBe(false);
  expect(root.querySelector<HTMLButtonElement>("[data-open-settings]")!.disabled).toBe(false);
  click(root, "[data-new-chat]");
  await flush();
  inputComposer(root, "unrelated draft");
  const local = root.querySelector<HTMLButtonElement>(`[data-session-id='${owner}']`)!;
  expect(local.textContent).toContain("Working");
  local.click();
  await flush();
  expect(store.getState().activeSessionId).toBe(owner);
  expect(composer(root).value).toBe("");
  pending.resolve({ answer: "done", metadata, created: true });
  await flush();
  expect(root.querySelectorAll(`[data-conversation-id='${metadata.id}']`)).toHaveLength(1);
});

test("background request events preserve settings inputs and focus", async () => {
  const { api, root, store } = setup();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  await store.initialize();
  inputComposer(root, "task");
  click(root, "[data-send]");
  click(root, "[data-open-settings]");
  const key = root.querySelector<HTMLInputElement>("[data-settings-api-key]")!;
  expect(key).not.toBeNull();
  key.focus();
  key.value = "draft credential";
  key.dispatchEvent(new Event("input", { bubbles: true }));
  api.eventSink!({ event: "runtimeStatus", data: { status: "thinking" } });
  api.eventSink!({ event: "approvalRequested", data: { sequence: 0,
    request: { id: "wait", tool: "exec_command", arguments: "{}", reason: "command" } } });
  api.eventSink!({ event: "delta", data: { content: "background text" } });
  pending.resolve({ answer: "done", metadata, created: true });
  await flush();
  expect(root.querySelector("[data-settings-api-key]")).toBe(key);
  expect(key.value).toBe("draft credential");
  expect(document.activeElement).toBe(key);
  expect(store.getState().screen).toBe("settings");
});

test("streaming batches text updates and preserves a reader's scroll position", async () => {
  const frames = new Map<number, FrameRequestCallback>();
  let nextFrame = 0;
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
    frames.set(++nextFrame, callback);
    return nextFrame;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => frames.delete(id));
  const { api, root, store } = setup();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  await store.initialize();
  inputComposer(root, "long task");
  click(root, "[data-send]");
  const sidebarButton = root.querySelector("[data-new-chat]");
  const messages = root.querySelector<HTMLElement>("[data-messages]")!;
  Object.defineProperty(messages, "scrollHeight", { configurable: true, value: 2000 });
  Object.defineProperty(messages, "clientHeight", { configurable: true, value: 500 });
  messages.scrollTop = 300;
  for (const content of ["one", " two", " three"]) {
    api.eventSink!({ event: "delta", data: { content } });
  }
  expect(root.querySelector("[data-message-role='assistant']")!.textContent).not.toContain("one two three");
  expect(frames.size).toBe(1);
  const callbacks = [...frames.values()];
  frames.clear();
  callbacks.forEach((callback) => callback(0));
  expect(root.querySelector("[data-message-role='assistant']")!.textContent).toContain("one two three");
  expect(messages.scrollTop).toBe(300);
  expect(root.querySelector("[data-new-chat]")).toBe(sidebarButton);
  api.eventSink!({ event: "toolRequested", data: { sequence: 0, tool: "pwd", arguments: "{}" } });
  const activityFrames = [...frames.values()];
  frames.clear();
  activityFrames.forEach((callback) => callback(1));
  expect(root.querySelector("[data-new-chat]")).toBe(sidebarButton);
  expect(messages.scrollTop).toBe(300);
  pending.resolve({ answer: "one two three", metadata, created: true });
  await flush();
  expect(messages.scrollTop).toBe(300);
  vi.unstubAllGlobals();
});

test("a late send completion cannot replace another chat's composer", async () => {
  const { api, root, store } = setup();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  await store.initialize();
  inputComposer(root, "first request");
  click(root, "[data-send]");
  await store.newChat();
  inputComposer(root, "keep this text");
  const input = composer(root);
  input.focus();
  input.setSelectionRange(3, 3);
  pending.reject(new Error("background failure"));
  await flush();
  expect(composer(root)).toBe(input);
  expect(input.value).toBe("keep this text");
  expect(document.activeElement).toBe(input);
  expect(input.selectionStart).toBe(3);
  const failed = root.querySelector<HTMLButtonElement>("[data-session-id]")!;
  expect(failed.textContent).toContain("Failed");
});

test("background approvals do not replace another chat's rename input", async () => {
  const api = new ViewApi();
  api.list = Promise.resolve([metadata]);
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const { root, store } = setup(api);
  await store.initialize();
  inputComposer(root, "background task");
  click(root, "[data-send]");
  const backgroundEvents = api.eventSink!;
  await store.selectConversation(metadata.id);
  click(root, "[data-conversation-menu]");
  click(root, "[data-rename]");
  const input = root.querySelector<HTMLInputElement>("[data-rename-input]")!;
  input.value = "an edited title";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  input.focus();
  input.setSelectionRange(3, 3);
  backgroundEvents({ event: "approvalRequested", data: { sequence: 0,
    request: { id: "background-approval", tool: "exec_command", arguments: "{}", reason: "command" } } });
  expect(root.querySelector("[data-rename-input]")).toBe(input);
  expect(document.activeElement).toBe(input);
  expect(input.selectionStart).toBe(3);
  expect(root.querySelector("[data-session-id]")?.textContent).toContain("Needs approval");
  pending.reject(new Error("approval expired"));
  await flush();
});

test("Settings credential removal and replacement stay consistent while inputs keep focus", async () => {
  const { api, root, store } = setup();
  api.settings = { ...settings, apiKeySource: "settings" };
  await store.initialize();
  click(root, "[data-open-settings]");
  const key = root.querySelector<HTMLInputElement>("[data-settings-api-key]")!;
  const clear = root.querySelector<HTMLInputElement>(".settings-check input")!;
  key.focus();
  key.value = "replacement";
  key.dispatchEvent(new Event("input", { bubbles: true }));
  clear.focus();
  clear.click();
  expect(store.getState().settingsDraft?.apiKey).toBe("");
  expect(key.value).toBe("");
  expect(document.activeElement).toBe(clear);
  key.focus();
  key.value = "another key";
  key.dispatchEvent(new Event("input", { bubbles: true }));
  expect(store.getState().settingsDraft?.clearApiKey).toBe(false);
  expect(clear.checked).toBe(false);
  expect(document.activeElement).toBe(key);
});

test("a failed history load disables sending until the conversation can be reloaded", async () => {
  const { api, root, store } = setup();
  api.list = Promise.resolve([metadata]);
  api.load = async () => { throw new Error("read failed"); };
  await store.initialize();
  await store.selectConversation(metadata.id);
  inputComposer(root, "continue");
  expect(root.querySelector<HTMLButtonElement>("[data-send]")!.disabled).toBe(true);
  expect(root.textContent).toContain("read failed");
  api.load = async () => conversation();
  await store.selectConversation(metadata.id);
  expect(root.querySelector<HTMLButtonElement>("[data-send]")!.disabled).toBe(false);
});


test("model names stay clean while the context ring follows the selected limit", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  api.availableModels = [
    { id: "deepseek-flash", name: "Flash", contextWindow: 1048576, maxOutputTokens: 393216 },
    { id: "deepseek-v4-pro", name: "Pro", contextWindow: 128000 },
  ];
  const { root, store } = setup(api);
  await store.initialize();
  const picker = root.querySelector<HTMLSelectElement>("[data-model-select]")!;
  expect([...picker.options].map((option) => option.textContent)).toEqual(["Flash", "Pro"]);
  const ring = root.querySelector<HTMLButtonElement>("[data-context-meter]");
  expect(ring).not.toBeNull();
  expect(root.querySelector("[data-composer-controls]")?.contains(ring)).toBe(true);
  expect(root.querySelector("[data-model-picker]")?.contains(ring)).toBe(false);
  expect(root.querySelector("[data-context-percent]")?.textContent).toBe("—");
  expect(root.querySelector("[data-model-feedback-host] [data-model-context]")).toBeNull();
  expect(root.querySelector("[data-model-context]")?.textContent).toBe("Max context: 1,048,576 tokens (input + output)");
  picker.value = "deepseek-v4-pro";
  picker.dispatchEvent(new Event("change", { bubbles: true }));
  await flush();
  expect(root.querySelector("[data-model-context]")?.textContent).toBe("Max context: 128,000 tokens (input + output)");
});

test("missing model metadata stays unknown and discovery retry supplies the limit", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  api.listModels = async () => { throw new Error("catalog unavailable"); };
  const { root, store } = setup(api);
  await store.initialize();
  expect(root.querySelector("[data-model-context]")?.textContent).toBe("Max context: Unknown");
  api.listModels = async () => [{ id: "deepseek-flash", name: "Flash", contextWindow: 64000 }];
  await store.retryModels();
  expect(root.querySelector("[data-model-context]")?.textContent).toContain("64,000");
});

test("invalid or unlisted model context limits are never guessed", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "environment", environmentOverrides: ["model"] };
  api.availableModels = [{ id: "deepseek-flash", name: "Flash", contextWindow: 0 }];
  const { root, store } = setup(api);
  await store.initialize();
  expect(root.querySelector("[data-model-context]")?.textContent).toBe("Max context: Unknown");
  api.availableModels = [{ id: "another-model", name: "Another", contextWindow: 128000 }];
  await store.retryModels();
  expect(root.querySelector("[data-model-context]")?.textContent).toBe("Max context: Unknown");
});


test("the context ring opens details without sending and survives streamed updates", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  api.availableModels = [{ id: "deepseek-flash", name: "Flash", contextWindow: 128000 }];
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const { root, store } = setup(api);
  await store.initialize();
  inputComposer(root, "work");
  const ring = root.querySelector<HTMLButtonElement>("[data-context-meter]")!;
  ring.click();
  expect(api.askCount).toBe(0);
  expect(root.querySelector<HTMLElement>("[data-context-tooltip]")!.hidden).toBe(false);
  expect(root.querySelector("[data-context-ratio]")?.textContent).toBe("— / 128,000 tokens");
  click(root, "[data-send]");
  expect(root.querySelector("[data-context-meter]")).toBe(ring);
  api.eventSink!({ event: "delta", data: { content: "working" } });
  await flushStreaming();
  expect(root.querySelector("[data-context-meter]")).toBe(ring);
  pending.resolve({ answer: "done", metadata, created: true });
  await flush();
});

test("the ring shows last request input plus output and ignores another model's usage", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings", source: {provider:"deepseek",sourceId:"current"} };
  api.availableModels = [
    { id: "deepseek-flash", name: "Flash", contextWindow: 128000 },
    { id: "deepseek-v4-pro", name: "Pro", contextWindow: 128000 },
  ];
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const { root, store } = setup(api);
  await store.initialize();
  inputComposer(root, "hello");
  click(root, "[data-send]");
  const usage = { source: {provider:"deepseek" as const,sourceId:"current"}, model: "deepseek-flash", inputTokens: 15000, outputTokens: 1000, totalTokens: 16000 };
  api.eventSink!({ event: "usage", data: { usage } });
  expect(root.querySelector("[data-context-percent]")?.textContent).toBe("13%");
  expect(root.querySelector("[data-context-ratio]")?.textContent).toBe("16,000 / 128,000 tokens");
  expect(root.querySelector("[data-context-tooltip]")?.textContent).toContain("Input: 15,000");
  expect(root.querySelector("[data-context-tooltip]")?.textContent).toContain("Output: 1,000");
  pending.resolve({ answer: "done", metadata, created: true, usage });
  await flush();
  await store.selectModel("deepseek-v4-pro");
  expect(root.querySelector("[data-context-percent]")?.textContent).toBe("—");
  await store.selectModel("deepseek-flash");
  expect(root.querySelector("[data-context-percent]")?.textContent).toBe("13%");
});


test("custom composer menus save model and access through visible options", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  const { root, store } = setup(api);
  await store.initialize();
  const model = root.querySelector<HTMLButtonElement>('.composer-picker-trigger[data-picker-label="Model"]')!;
  expect(model).not.toBeNull();
  model.click();
  const pro = [...root.querySelectorAll<HTMLElement>('[role="option"]')].find((row) => row.textContent?.includes("DeepSeek V4 Pro"))!;
  pro.click();
  await flush();
  expect(api.selectedModels).toEqual(["deepseek-v4-pro"]);
  const access = root.querySelector<HTMLButtonElement>('.composer-picker-trigger[data-picker-label="Tool access"]')!;
  access.click();
  const workspace = [...root.querySelectorAll<HTMLElement>('[role="option"]')].find((row) => row.textContent?.includes("Workspace"))!;
  workspace.click();
  await flush();
  expect(store.getState().activePermissionMode).toBe("workspace");
});

test("rerendering an open picker restores focus to its trigger", async () => {
  const api = new ViewApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  const { root, store } = setup(api);
  await store.initialize();
  root.querySelector<HTMLButtonElement>('[data-picker-label="Model"]')!.click();
  expect(document.activeElement?.getAttribute("role")).toBe("listbox");
  await store.selectPermissionMode("workspace");
  expect(document.activeElement).toBe(root.querySelector('[data-picker-label="Model"]'));
});

test("the same memory disclosure stays open while the composer changes", async () => {
 const api=new ViewApi();const saved=conversation();
 saved.memory={version:1,conversationId:metadata.id,checkpointId:"saved",createdAt:metadata.createdAt,model:"fake",compactedMessageCount:1,blocks:[{startIndex:0,endIndexExclusive:1,content:"Remember the goal"}]};
 api.load=async()=>saved;
 const {root,store}=setup(api);await store.initialize();await store.selectConversation(metadata.id);
 const details=root.querySelector<HTMLDetailsElement>("[data-memory-checkpoint]")!;
 details.open=true;
 store.setDraft("typing");
 await store.selectPermissionMode("workspace");
 expect(root.querySelector<HTMLDetailsElement>("[data-memory-checkpoint]")?.open).toBe(true);
});

test("automatic compaction exposes cancellation while the answer is pending", async () => {
 const api=new ViewApi();const pending=deferred<ConversationAskResult>();api.askImpl=()=>pending.promise;
 let cancelled=0;api.cancelCompaction=async()=>{cancelled++;};
 const {root,store}=setup(api);await store.initialize();await store.selectConversation(metadata.id);
 store.setDraft("next");const sending=store.send();
 api.eventSink!({event:"compaction",data:{progress:{completedBlocks:0,totalBlocks:3}}});
 const cancel=[...root.querySelectorAll<HTMLButtonElement>("button")].filter((button)=>button.textContent==="Cancel compaction");
 expect(cancel).toHaveLength(1);cancel[0].click();await Promise.resolve();expect(cancelled).toBe(1);
 pending.resolve({answer:"done",metadata,created:false});await sending;
});

test.each(["Enter", "click"])("selecting a task with %s runs immediately and shows progress", async (selection) => {
  const api = new ViewApi(); api.settings = {...settings, apiKeySource: "settings"};
  const pending = deferred<import("./types").TaskResult>();
  let calls = 0; api.runTask = (taskId, args, id, _onEvent) => {
    expect(taskId).toBe("conversation.compact"); expect(args).toEqual({}); expect(id).toBe(metadata.id);
    calls++; return pending.promise;
  };
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const before = store.getState().messages;
  const textarea = root.querySelector<HTMLTextAreaElement>("[data-composer]")!;
  textarea.value = selection === "click" ? "/SUMMARIZE" : "/"; textarea.focus(); textarea.dispatchEvent(new Event("input", {bubbles: true}));
  expect(root.textContent).toContain("Summarize older context");
  if (selection === "Enter") textarea.dispatchEvent(new KeyboardEvent("keydown", {key: "Enter", bubbles: true, cancelable: true}));
  else root.querySelector<HTMLElement>('.slash-menu [role="option"]')!.click();
  expect(calls).toBe(1); expect(textarea.value).toBe(""); expect(api.askCount).toBe(0);
  expect(root.textContent).toContain("Compacting context"); expect(store.getState().messages).toEqual(before);
  pending.resolve({taskId: "conversation.compact", outcome: {kind: "compaction", result: {memory: null, message: "Compacted"}}});
  await flush(); expect(root.textContent).toContain("Compacted");
});

test("Send or Enter after dismissing the menu sends literal slash text to the agent", async () => {
  const api = new ViewApi(); api.settings = {...settings, apiKeySource: "settings"};
  let tasks = 0; api.runTask = async () => {tasks++; throw new Error("must not run");};
  const {root, store} = setup(api); await store.initialize();
  const textarea = root.querySelector<HTMLTextAreaElement>("[data-composer]")!;
  textarea.value = "/compact"; textarea.focus(); textarea.dispatchEvent(new Event("input", {bubbles: true}));
  root.querySelector<HTMLButtonElement>("[data-send]")!.click(); await flush();
  expect(api.askCount).toBe(1); expect(tasks).toBe(0);
  expect(store.getState().messages.some(message => message.role === "user" && message.content === "/compact")).toBe(true);
  textarea.value = "/compact"; textarea.focus(); textarea.dispatchEvent(new Event("input", {bubbles: true}));
  textarea.dispatchEvent(new KeyboardEvent("keydown", {key: "Escape", bubbles: true, cancelable: true}));
  textarea.dispatchEvent(new KeyboardEvent("keydown", {key: "Enter", bubbles: true, cancelable: true})); await flush();
  expect(api.askCount).toBe(2); expect(tasks).toBe(0);
});

test("a selected task cannot replace the composer after switching chats", async () => {
  const api = new ViewApi(); api.settings = {...settings, apiKeySource: "settings"};
  const pending = deferred<import("./types").TaskResult>(); api.runTask = () => pending.promise;
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const textarea = root.querySelector<HTMLTextAreaElement>("[data-composer]")!;
  textarea.value = "/"; textarea.focus(); textarea.dispatchEvent(new Event("input", {bubbles: true}));
  root.querySelector<HTMLElement>('.slash-menu [role="option"]')!.click();
  await store.newChat(); textarea.value = "other chat draft"; textarea.dispatchEvent(new Event("input", {bubbles: true}));
  pending.resolve({taskId: "conversation.compact", outcome: {kind: "compaction", result: {memory: null, message: "Compacted"}}}); await flush();
  expect(textarea.value).toBe("other chat draft"); expect(store.getState().draftText).toBe("other chat draft");
  expect(root.textContent).not.toContain("Compacted");
});

test("failed compaction has a retry card without duplicating the raw error banner", async () => {
  const api = new ViewApi(); api.settings = {...settings, apiKeySource: "settings"};
  let count = 0; const pending = deferred<import("./types").TaskResult>();
  api.runTask = (taskId, args, id) => {
    count++; expect(taskId).toBe("conversation.compact"); expect(args).toEqual({}); expect(id).toBe(metadata.id);
    return count === 1 ? Promise.reject(new Error("Summary reached its 2048-token output limit")) : pending.promise;
  };
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  store.setDraft("/"); await store.runTask(taskFixtures[0], {});
  const card = root.querySelector<HTMLElement>('[data-compaction-status]')!;
  expect(card).not.toBeNull(); expect(card.textContent).toContain("Compaction failed");
  expect(root.querySelector('.error-notice')).toBeNull();
  const textarea = composer(root); textarea.value = "my next message"; textarea.dispatchEvent(new Event("input", {bubbles: true}));
  card.querySelector<HTMLButtonElement>('[data-retry-compaction]')!.click();
  expect(count).toBe(2); expect(root.textContent).toContain("Compacting context");
  expect(textarea.value).toBe("my next message");
  pending.resolve({taskId: "conversation.compact", outcome: {kind: "compaction", result: {memory: null, message: "Compacted"}}}); await flush();
  expect(root.textContent).toContain("Compaction finished"); expect(textarea.value).toBe("my next message");
  expect(store.getState().draftText).toBe("my next message");
});

test("automatic compaction failures show the compaction card and keep the failed prompt", async () => {
  const api = new ViewApi(); const pending = deferred<ConversationAskResult>(); api.askImpl = () => pending.promise;
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  store.setDraft("continue working"); const sending = store.send();
  api.eventSink!({event: "compaction", data: {progress: {completedBlocks: 0, totalBlocks: 3}}});
  pending.reject(new Error("Summary response was empty; original memory retained")); await sending;
  expect(root.querySelector('[data-compaction-status]')?.textContent).toContain("Compaction failed");
  expect(root.querySelector('.error-notice')).toBeNull(); expect(store.getState().draftText).toBe("continue working");
});

test("a background compaction failure and retry remain in their owning chat", async () => {
  const api = new ViewApi(); api.settings = {...settings, apiKeySource: "settings"};
  const pending = deferred<import("./types").TaskResult>(); api.runTask = () => pending.promise;
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const owner = store.getState().activeSessionId;
  const running = store.runTask(taskFixtures[0], {}); await store.newChat(); store.setDraft("other draft");
  pending.reject(new Error("Summary response was empty")); await running;
  expect(root.querySelector<HTMLElement>('[data-compaction-status]')?.hidden).toBe(true);
  expect(store.getState().draftText).toBe("other draft");
  await store.selectSession(owner);
  expect(root.querySelector('[data-compaction-status]')?.textContent).toContain("Compaction failed");
  expect(root.querySelector('[data-retry-compaction]')).not.toBeNull();
});

test("visible compaction stays in the existing notice grid row", async () => {
  const api = new ViewApi(); const pending = deferred<ConversationAskResult>(); api.askImpl = () => pending.promise;
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  store.setDraft("next"); const sending = store.send();
  api.eventSink!({event: "compaction", data: {progress: {completedBlocks: 0, totalBlocks: 3}}});
  const card = root.querySelector<HTMLElement>('[data-compaction-status]')!;
  const notices = root.querySelector<HTMLElement>('[data-notices]')!;
  expect(card.hidden).toBe(false);
  // display:contents exposes direct children to the four-row main grid.
  // Card and notices must share its one feedback item, leaving messages/composer tracks intact.
  expect(card.parentElement).toBe(notices.parentElement);
  expect(card.parentElement?.classList.contains("notice-area")).toBe(true);
  pending.resolve({answer: "done", metadata, created: false}); await sending;
});

test("same model usage requires matching provider source and legacy unknown is hidden", async () => {
  const api = new ViewApi();
  const source = {provider:"deepseek" as const,sourceId:"current"};
  api.settings = { ...settings, apiKeySource:"settings", source };
  api.availableModels = [{id:"deepseek-flash",name:"Flash",contextWindow:6000}];
  const pending = deferred<ConversationAskResult>(); api.askImpl = () => pending.promise;
  const {root,store} = setup(api); await store.initialize();
  inputComposer(root,"hello"); click(root,"[data-send]");
  const reading={model:"deepseek-flash",inputTokens:1200,outputTokens:300,totalTokens:1500};
  for (const wrong of [undefined,{provider:"openai" as const,sourceId:"another"},{provider:"deepseek" as const,sourceId:"old-endpoint"}]) {
    api.eventSink!({event:"usage",data:{usage:{...reading,source:wrong}}});
    expect(root.querySelector("[data-context-percent]")?.textContent).toBe("—");
  }
  const usage={...reading,source};
  api.eventSink!({event:"usage",data:{usage}});
  expect(root.querySelector("[data-context-percent]")?.textContent).toBe("25%");
  pending.resolve({answer:"done",metadata,created:true,usage}); await flush();
});

test("agent progress replaces the live message and final answer replaces progress", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const {root, store} = setup(api);
  await store.initialize();
  store.setDraft("do some work"); const sending = store.send();
  api.eventSink!({event: "runtimeStatus", data: {status: "preparingAnswer"}});
  await flushStreaming();
  expect(root.textContent).not.toContain("Preparing answer");
  api.eventSink!({event: "progress", data: {message: "I will inspect the files."}});
  await flushStreaming();
  const content = () => root.querySelector(".message-assistant .message-content")!;
  expect(content().textContent).toBe("I will inspect the files.");
  api.eventSink!({event: "progress", data: {message: "I will test the changes. <img src=x>"}});
  await flushStreaming();
  expect(content().textContent).toBe("I will test the changes. <img src=x>");
  expect(content().querySelector("img")).toBeNull();
  api.eventSink!({event: "delta", data: {content: "Verified answer"}});
  await flushStreaming();
  expect(content().textContent?.trim()).toBe("Verified answer");
  pending.resolve({answer: "Verified answer", metadata, created: true, activities: [{
    sequence: 0, kind: "status", tool: null, arguments: null, outcome: null,
    summary: "Preparing answer", details: null, createdAt: "2026-10-23T00:00:00Z",
  }]}); await sending;
  expect(root.textContent).not.toContain("Preparing answer");
  expect(content().textContent?.trim()).toBe("Verified answer");
  expect(root.querySelectorAll(".message-assistant")).toHaveLength(1);
});


test("streamed progress previews update the bubble and can be discarded before final", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const {root, store} = setup(api);
  await store.initialize();
  store.setDraft("work"); const sending = store.send();
  const content = () => root.querySelector(".message-assistant .message-content")!;
  api.eventSink!({event: "progress", data: {message: "Previous update"}});
  api.eventSink!({event: "progressPreview", data: {message: "I will inspect"}});
  await flushStreaming();
  expect(content().textContent).toBe("I will inspect");
  api.eventSink!({event: "progressPreview", data: {message: "I will inspect files. <img src=x>"}});
  await flushStreaming();
  expect(content().textContent).toBe("I will inspect files. <img src=x>");
  expect(content().querySelector("img")).toBeNull();
  api.eventSink!({event: "progressPreview", data: {message: null}});
  await flushStreaming();
  expect(content().textContent).toBe("Previous update");
  api.eventSink!({event: "progressPreview", data: {message: "Another step"}});
  api.eventSink!({event: "delta", data: {content: "Done"}});
  await flushStreaming();
  expect(content().textContent?.trim()).toBe("Done");
  pending.resolve({answer: "Done", metadata, created: true}); await sending;
  api.eventSink!({event: "progressPreview", data: {message: "stale"}});
  expect(store.getState().messages.at(-1)?.progressPreview).toBeUndefined();
  expect(content().textContent?.trim()).toBe("Done");
});


test("long tool runs show one current call and retain complete collapsed saved history", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const {root, store} = setup(api);
  await store.initialize();
  store.setDraft("many tools"); const sending = store.send();
  api.eventSink!({event: "runtimeStatus", data: {status: "thinking"}});
  await flushStreaming();
  expect(root.querySelector("[data-current-tool]")).toBeNull();
  for (let sequence = 0; sequence < 200; sequence++) {
    api.eventSink!({event: "toolRequested", data: {sequence, tool: `tool_${sequence}`, arguments: "{}"}});
  }
  api.eventSink!({event: "toolStarted", data: {sequence: 199, tool: "tool_199"}});
  await flushStreaming();
  const current = () => root.querySelector<HTMLElement>("[data-current-tool]")!;
  const disclosure = () => current().querySelector<HTMLDetailsElement>(".tool-terminal-details")!;
  expect(root.querySelectorAll("[data-current-tool]")).toHaveLength(1);
  expect(root.querySelector("[data-live-activity]")).toBeNull();
  expect(current().querySelector(".tool-terminal-header")?.textContent).toContain("tool_199");
  expect(current().querySelector(".tool-terminal-header")?.textContent).toContain("Running");
  expect(current().querySelectorAll(".activity-row")).toHaveLength(1);
  expect(current().textContent).not.toContain("tool_198");
  expect(disclosure().open).toBe(false);
  const content = root.querySelector(".message-assistant .message-content")!;
  expect([...content.parentElement!.children].indexOf(current())).toBeGreaterThan([...content.parentElement!.children].indexOf(content));
  disclosure().open = true;
  api.eventSink!({event: "toolFinished", data: {sequence: 198, tool: "tool_198", success: true, summary: "Old completed", details: "old output"}});
  await flushStreaming();
  expect(current().querySelector(".tool-terminal-header")?.textContent).toContain("tool_199");
  expect(disclosure().open).toBe(true);
  store.setDraft("keep my draft");
  expect(disclosure().open).toBe(true);
  api.eventSink!({event: "toolFinished", data: {sequence: 199, tool: "tool_199", success: false, summary: "Current failed", details: "current error"}});
  await flushStreaming();
  expect(current()).toBeNull();
  api.eventSink!({event: "toolRequested", data: {sequence: 200, tool: "next_tool", arguments: "{}"}});
  await flushStreaming();
  expect(current().querySelector(".tool-terminal-header")?.textContent).toContain("next_tool");
  expect(disclosure().open).toBe(false);
  const activities: ActivityRecord[] = Array.from({length: 201}, (_, sequence) => ({
    sequence, kind: "toolResult", tool: `tool_${sequence}`, arguments: "{}", outcome: "succeeded", summary: `Saved call ${sequence}`, details: null, createdAt: metadata.updatedAt,
  }));
  pending.resolve({answer: "Done", metadata, created: true, activities}); await sending;
  expect(root.querySelector("[data-current-tool]")).toBeNull();
  const history = root.querySelector<HTMLDetailsElement>(".message-assistant [data-activity]")!;
  expect(history.open).toBe(false);
  expect(history.querySelectorAll(".activity-row")).toHaveLength(201);
  expect(store.getState().messages.at(-1)?.activity).toHaveLength(201);
});

test("Settings permission changes preserve keyboard focus", async () => {
  const {root,store}=setup();await store.initialize();store.openSettings();store.selectSettingsSection("permissions");
  const radio=root.querySelector<HTMLInputElement>('[data-settings-permission-mode][value="workspace"]')!;
  radio.focus();radio.checked=true;radio.dispatchEvent(new Event("change",{bubbles:true}));
  expect(document.activeElement).toBe(root.querySelector('[data-settings-permission-mode][value="workspace"]'));
});

test("Settings navigation keeps keyboard focus during background updates", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = async () => pending.promise;
  const {root,store}=setup(api);await store.initialize();
  store.setDraft("Background request");const sending=store.send();store.openSettings();
  const nav=root.querySelector<HTMLButtonElement>('[data-settings-category="models"]')!;nav.focus();
  pending.resolve({answer:"Done",metadata,created:true});await sending;
  expect(document.activeElement).toBe(nav);
});


test("tool execution appears inline as a terminal with readable command and output", async () => {
  const api = new ViewApi();
  const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const listProcesses = vi.spyOn(api, "listProcesses");
  const {root, store} = setup(api);
  await store.initialize();
  expect(root.querySelector(".processes-panel")).toBeNull();
  expect(listProcesses).not.toHaveBeenCalled();
  store.setDraft("run a command"); const sending = store.send();
  const command = "printf 'Xin chào\\n'";
  api.eventSink!({event: "toolRequested", data: {sequence: 0, tool: "exec_command", arguments: JSON.stringify({command})}});
  api.eventSink!({event: "toolStarted", data: {sequence: 0, tool: "exec_command"}});
  await flushStreaming();
  const card = () => root.querySelector<HTMLElement>("[data-current-tool]")!;
  expect(card().querySelector(".tool-terminal-command")?.textContent).toBe("$ " + command);
  expect(card().querySelector(".tool-terminal-output")?.textContent).toContain("Waiting for output");
  api.eventSink!({event: "toolFinished", data: {sequence: 0, tool: "exec_command", success: false, summary: "Command exited", details: JSON.stringify({stdout: "Xin chào\n<img src=x>\n", stderr: "an error\n", exit_code: 1})}});
  await flushStreaming();
  expect(card()).toBeNull();
  pending.resolve({answer: "Done", metadata, created: true}); await sending;
});


test("saved tool output remains readable and preserves truncation and session metadata", async () => {
  const api = new ViewApi();
  api.load = async (): Promise<Conversation> => ({...conversation(), activities: [{turnId: "turn-output", assistantMessageIndex: 1, records: [{
    sequence: 0, kind: "toolResult", tool: "read_process", arguments: '{"session_id":"owned"}',
    outcome: "succeeded", summary: "Read process", createdAt: metadata.updatedAt,
    details: JSON.stringify({stdout: "tick 4\ntick 5\n", stderr: "", stdout_truncated: true, session_id: "owned", running: true}),
  }]}]});
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const output = root.querySelector("[data-activity] .tool-terminal-output");
  expect(output?.textContent).toContain("tick 4\ntick 5");
  expect(output?.textContent).toContain("[Earlier output was truncated]");
  expect(output?.textContent).toContain("[session owned · running]");
  expect(root.querySelector<HTMLDetailsElement>("[data-activity]")?.open).toBe(false);
});


test.each(["succeeded", "failed", "denied"] as const)("terminal hides immediately after %s, before the answer completes", async outcome => {
  const api = new ViewApi(); const pending = deferred<ConversationAskResult>();
  api.askImpl = () => pending.promise;
  const {root, store} = setup(api); await store.initialize();
  store.setDraft("run a tool"); const sending = store.send();
  api.eventSink!({event: "toolRequested", data: {sequence: 0, tool: "exec_command", arguments: "{}"}});
  api.eventSink!({event: "toolStarted", data: {sequence: 0, tool: "exec_command"}});
  await flushStreaming(); expect(root.querySelector("[data-current-tool]")).not.toBeNull();
  if (outcome === "denied") api.eventSink!({event: "toolDenied", data: {sequence: 0, tool: "exec_command", summary: "Denied"}});
  else api.eventSink!({event: "toolFinished", data: {sequence: 0, tool: "exec_command", success: outcome === "succeeded", summary: "Finished", details: "output"}});
  await flushStreaming(); expect(root.querySelector("[data-current-tool]")).toBeNull();
  api.eventSink!({event: "delta", data: {content: "Here is the answer"}});
  await flushStreaming(); expect(root.querySelector("[data-current-tool]")).toBeNull();
  api.eventSink!({event: "toolRequested", data: {sequence: 1, tool: "read_process", arguments: "{}"}});
  await flushStreaming(); expect(root.querySelector("[data-current-tool]")?.textContent).toContain("read_process");
  pending.resolve({answer: "Done", metadata, created: true}); await sending;
});

test("saved process tails show per-stream line positions and retention loss as plain text", async () => {
  const api = new ViewApi();
  api.load = async (): Promise<Conversation> => ({...conversation(), activities: [{turnId: "tail", assistantMessageIndex: 1, records: [{
    sequence: 0, kind: "toolResult", tool: "read_process", arguments: '{"session_id":"owned","tail_lines":2}',
    outcome: "succeeded", summary: "Read process", createdAt: metadata.updatedAt,
    details: JSON.stringify({
      session_id: "owned", running: true, tail_lines: 2, display_truncated: true,
      stdout: "partial\n<img src=x>\n", stderr: "warning\n",
      stdout_view: {start_byte: 100, end_byte: 120, total_bytes: 120, start_line: 8, end_line: 9, total_lines: 9, returned_lines: 2, lines_after: 0, starts_mid_line: true, older_output_dropped: true, has_more: false},
      stderr_view: {start_byte: 0, end_byte: 8, total_bytes: 8, start_line: 1, end_line: 1, total_lines: 1, returned_lines: 1, lines_after: 0, starts_mid_line: false, older_output_dropped: false, has_more: false},
    }),
  }]}]});
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const output = root.querySelector("[data-activity] .tool-terminal-output")!;
  expect(output.textContent).toContain("Tail: up to 2 lines per stream");
  expect(output.textContent).toContain("Display shortened; positions describe full captured output");
  expect(output.textContent).toContain("stdout · captured lines 8–9 of 9");
  expect(output.textContent).toContain("bytes 100–120 of 120");
  expect(output.textContent).toContain("Latest readable output at capture");
  expect(output.textContent).toContain("Older stdout output was dropped from the buffer");
  expect(output.textContent).toContain("First stdout line is partial");
  expect(output.textContent).toContain("stderr · captured lines 1–1 of 1");
  expect(output.textContent).toContain("<img src=x>");
  expect(output.querySelector("img")).toBeNull();
  expect(root.querySelector(".processes-panel")).toBeNull();
});

test("process position labels distinguish pending bytes from an empty completed stream", async () => {
  const api = new ViewApi();
  api.load = async (): Promise<Conversation> => ({...conversation(), activities: [{turnId: "pending-tail", assistantMessageIndex: 1, records: [{
    sequence: 0, kind: "toolResult", tool: "read_process", arguments: '{}', outcome: "succeeded", summary: "Read process", createdAt: metadata.updatedAt,
    details: JSON.stringify({session_id: "owned", running: true, stdout: "one\n", stderr: "",
      stdout_view: {start_byte: 0, end_byte: 4, total_bytes: 6, start_line: 1, end_line: 1, total_lines: 2, returned_lines: 1, lines_after: 1, starts_mid_line: false, older_output_dropped: false, has_more: true},
      stderr_view: {start_byte: 0, end_byte: 0, total_bytes: 0, start_line: null, end_line: null, total_lines: 0, returned_lines: 0, lines_after: null, starts_mid_line: false, older_output_dropped: false, has_more: false},
    }),
  }]}]});
  const {root, store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const output = root.querySelector("[data-activity] .tool-terminal-output")!;
  expect(output.textContent).toContain("stdout · captured lines 1–1 of 2");
  expect(output.textContent).toContain("1 line(s) after this range");
  expect(output.textContent).toContain("Pending bytes at capture");
  expect(output.textContent).toContain("stderr · no readable lines at capture");
});

test("command-limit typing and discard preserve the focused Settings field", async () => {
  const api = new ViewApi();
  const {root,store} = setup(api);
  await store.initialize();store.openSettings();store.selectSettingsSection("permissions");
  const input=root.querySelector<HTMLInputElement>('[data-settings-command-limit="perChat"]')!;
  input.focus();input.value="2";input.dispatchEvent(new Event("input",{bubbles:true}));
  expect(root.querySelector('[data-settings-command-limit="perChat"]')).toBe(input);
  expect(document.activeElement).toBe(input);
  expect(store.getState().settingsDraft?.processLimits?.perChat).toBe(2);
  store.discardSettingsChanges();
  const reset=root.querySelector<HTMLInputElement>('[data-settings-command-limit="perChat"]')!;
  expect(document.activeElement).toBe(reset);
  expect(reset.value).toBe("8");
});


test("delegated agents appear inside the assistant conversation instead of the composer", async () => {
  const listAgentRuns = vi.fn().mockResolvedValue([{
    run_id: "news-run", agent: "personal:ai-news-fetcher", task: "Fetch news", context_mode: "task_only", execution_mode: "parallel",
    status: "running", tools: [], progress: null, current_tool: null, started_at: metadata.createdAt,
    duration_ms: 10000, tool_calls: 0, result: null, error: null,
  }]);
  const api = Object.assign(new ViewApi(), {listAgentRuns});
  const pending = deferred<ConversationAskResult>(); api.askImpl = () => pending.promise;
  const {root, store} = setup(api); await store.initialize();
  expect(root.querySelector(".agent-runs")).toBeNull();
  expect(listAgentRuns).not.toHaveBeenCalled();
  store.setDraft("fetch news"); const sending = store.send();
  api.eventSink!({event: "toolRequested", data: {sequence: 0, tool: "call_agent", arguments: "{}"}});
  api.eventSink!({event: "toolStarted", data: {sequence: 0, tool: "call_agent"}});
  await flushStreaming();
  await vi.waitFor(() => expect(root.querySelector(".message-assistant [data-agent-run]")?.textContent).toContain("personal:ai-news-fetcher · Running · 10s"));
  expect(root.querySelector(".composer-wrap .agent-runs")).toBeNull();
  expect(root.querySelector("[data-current-tool]")).toBeNull();
  expect(root.querySelector<HTMLDetailsElement>(".agent-runs")?.hidden).toBe(false);
  expect(root.querySelector<HTMLElement>(".agent-runs > summary")?.hidden).toBe(true);
  const heading = root.querySelector<HTMLElement>("[data-agent-run] > summary")!;
  heading.tabIndex = 0; heading.focus(); store.setDraft("Keep this draft");
  expect(document.activeElement).toBe(heading);
  pending.resolve({answer: "Started", metadata, created: true}); await sending;
  expect(root.querySelector(".message-assistant [data-agent-run]")).not.toBeNull();
});

test("saved Wakeup reads show selected log text instead of the protocol envelope", async () => {
  const api = new ViewApi();
  api.load = async (): Promise<Conversation> => ({...conversation(), activities: [{turnId:"wakeup-read",assistantMessageIndex:1,records:[{
    sequence:0,kind:"toolResult",tool:"read_execution",arguments:'{"execution_id":"owned","tail_lines":2}',outcome:"succeeded",summary:"Selected output",createdAt:metadata.updatedAt,
    details:JSON.stringify({success:true,result:{execution:{execution_id:"owned",status:"running"},text:"line one\n<img src=x>\n",truncated:false,retention_loss:true,start_cursor:100,next_cursor:125,end_cursor:125}}),
  }]}]});
  const {root,store}=setup(api);await store.initialize();await store.selectConversation(metadata.id);
  const output=root.querySelector("[data-activity] .tool-terminal-output");
  expect(output?.textContent).toContain("line one\n<img src=x>");
  expect(output?.textContent).toContain("Earlier output");
  expect(output?.textContent).not.toContain('"text"');
  expect(output?.querySelector("img")).toBeNull();
});

test("model discovery updates capacity fields without remounting Settings inputs", async () => {
  const api = new ViewApi();
  const source = {provider: "deepseek" as const, sourceId: "capacity-source"};
  api.settings = {...settings, provider: "deepseek", source, apiKeySource: "settings", providers: [{
    provider: "deepseek", name: "DeepSeek", envPrefix: "DEEPSEEK", source, apiKeySource: "settings",
    baseUrl: settings.baseUrl, model: settings.model, activeModel: settings.activeModel, environmentOverrides: [],
    modelLimits: {}, capabilities: {}, allowKeyless: false, requestOutputTokens: 4096,
  }]};
  const {root, store} = setup(api); await store.initialize(); store.openSettings();
  const context = root.querySelector<HTMLInputElement>('[data-settings-field="Model context limit (tokens)"]')!;
  const key = root.querySelector<HTMLInputElement>("[data-settings-api-key]")!;
  key.focus(); key.value = "unsaved credential"; key.dispatchEvent(new Event("input", {bubbles: true}));
  const models = deferred<ModelInfo[]>(); api.listModels = () => models.promise;
  const pending = store.refreshSettingsModels();
  expect(root.querySelector('[data-settings-field="Model context limit (tokens)"]')).toBe(context);
  expect(root.querySelector<HTMLButtonElement>("[data-refresh-settings-models]")?.disabled).toBe(true);
  models.resolve([{id: settings.activeModel, name: "Known model", source, contextWindow: 512000, maxOutputTokens: 16384}]);
  await pending;
  expect(root.querySelector('[data-settings-field="Model context limit (tokens)"]')).toBe(context);
  expect(context.value).toBe("512000");
  expect(root.querySelector<HTMLInputElement>('[data-settings-field="Model output limit (tokens)"]')?.value).toBe("16384");
  expect(root.querySelector("[data-settings-api-key]")).toBe(key);
  expect(key.value).toBe("unsaved credential"); expect(document.activeElement).toBe(key);
  expect(root.querySelector<HTMLSelectElement>("[data-settings-model-list]")?.options[1].textContent).toBe("Known model");
  api.listModels = async () => { throw new Error("Discovery offline"); };
  await store.refreshSettingsModels();
  expect(root.textContent).toContain("Discovery offline");
  expect(root.querySelector('[data-settings-field="Model context limit (tokens)"]')).toBe(context);
  expect(context.value).toBe("512000"); expect(document.activeElement).toBe(key);
});

test("failed model request keeps preceding tool output inspectable", async () => {
  const api=new ViewApi(); const pending=deferred<ConversationAskResult>(); api.askImpl=()=>pending.promise;
  const {root,store}=setup(api); await store.initialize(); store.setDraft("inspect a file"); const sending=store.send(); await flush();
  api.eventSink!({event:"toolRequested",data:{sequence:0,tool:"read_execution",arguments:'{"execution_id":"owned"}'}});
  api.eventSink!({event:"toolStarted",data:{sequence:0,tool:"read_execution"}});
  api.eventSink!({event:"toolFinished",data:{sequence:0,tool:"read_execution",success:true,summary:"Read file content",details:"review-evidence-output"}});
  pending.reject(new Error("Provider connection lost")); await sending;
  expect(store.getState().toolActivity.some(call=>call.details==="review-evidence-output")).toBe(true);
  expect(root.textContent).toContain("review-evidence-output");
});

test("failed turn Activity stays with its chat and unfinished calls keep an unknown outcome", async () => {
  const api=new ViewApi(); const pending=deferred<ConversationAskResult>(); api.askImpl=()=>pending.promise;
  const {root,store}=setup(api); await store.initialize(); store.setDraft("run a command");
  const owner=store.getState().activeSessionId; const sending=store.send(); await flush();
  api.eventSink!({event:"toolRequested",data:{sequence:0,tool:"exec_command",arguments:'{"command":"echo hello"}'}});
  api.eventSink!({event:"toolStarted",data:{sequence:0,tool:"exec_command"}});
  pending.reject(new Error("Provider connection lost")); await sending;
  const assistant=store.getState().messages.find(message=>message.role==="assistant")!;
  expect(assistant.activity?.find(record=>record.tool==="exec_command")?.outcome).toBeNull();
  expect(root.querySelector("[data-activity]")?.textContent).toContain("exec_command");
  await store.newChat();
  expect(root.querySelector("[data-activity]")).toBeNull();
  await store.selectSession(owner);
  expect(root.querySelector("[data-activity]")?.textContent).toContain("exec_command");
  const retry=deferred<ConversationAskResult>(); api.askImpl=()=>retry.promise;
  store.setDraft("retry"); const resending=store.send(); await flush();
  expect(root.querySelector("[data-activity]")).toBeNull();
  retry.resolve({answer:"done",metadata,created:true,activities:[]}); await resending;
});

test("complete Wakeup process result uses readable process formatting", async () => {
  const api = new ViewApi();
  const output = {stdout:"hello\n<img src=x>\n",stderr:"",exit_code:0,session_id:"owned",running:false,stdout_truncated:false,stderr_truncated:false,
    stdout_view:{start_byte:0,end_byte:18,total_bytes:18,start_line:1,end_line:2,total_lines:2,returned_lines:2,lines_after:0,starts_mid_line:false,older_output_dropped:false,has_more:false},
    stderr_view:{start_byte:0,end_byte:0,total_bytes:0,start_line:null,end_line:null,total_lines:0,returned_lines:0,lines_after:0,starts_mid_line:false,older_output_dropped:false,has_more:false}};
  api.load = async () => ({...conversation(), activities: [{turnId:"review",assistantMessageIndex:1,records:[{
    sequence:0,kind:"toolResult",tool:"read_execution",arguments:'{"execution_id":"owned"}',outcome:"succeeded",summary:"Selected output",createdAt:metadata.updatedAt,
    details:JSON.stringify({success:true,result:{execution:{execution_id:"owned",tool:"exec_command",status:"succeeded"},text:JSON.stringify(output),format:"json",complete_result:true,truncated:false,retention_loss:false,error:null}}),
  }]}]});
  const {root,store}=setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const terminal = root.querySelector("[data-activity] .tool-terminal-output")!;
  expect(terminal.textContent).toContain("[stdout · captured lines 1–2");
  expect(terminal.textContent).toContain("[exit 0]");
  expect(terminal.textContent).toContain("<img src=x>");
  expect(terminal.querySelector("img")).toBeNull();
});


test.each([
  {format: "json", complete_result: true, text: '{"stdout":"missing truncation marker","stderr":""}'},
  {format: "json", complete_result: true, truncated: null, text: '{"stdout":"null truncation marker","stderr":""}'},
  {format: "json", complete_result: false, truncated: false, text: '{"stdout":"partial","stderr":""}'},
  {format: "json", complete_result: true, truncated: true, text: '{"stdout":"cut","stderr":""}'},
  {format: "text", complete_result: true, truncated: false, text: '{"stdout":"ordinary log","stderr":""}'},
  {format: "json", complete_result: true, truncated: false, text: '{"stdout":'},
])("Wakeup keeps partial, plain, or malformed output literal: $text", async (selected) => {
  const api = new ViewApi();
  api.load = async () => ({...conversation(), activities: [{turnId:"partial",assistantMessageIndex:1,records:[{
    sequence:0,kind:"toolResult",tool:"read_execution",arguments:null,outcome:"succeeded",summary:"Selected output",createdAt:metadata.updatedAt,
    details:JSON.stringify({success:true,result:{execution:{execution_id:"owned",tool:"exec_command",status:"succeeded"},...selected,retention_loss:false,error:null}}),
  }]}]});
  const {root,store}=setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  expect(root.querySelector("[data-activity] .tool-terminal-output")!.textContent).toContain(selected.text);
});


test("Wakeup does not interpret JSON file contents as process output", async () => {
  const api = new ViewApi();
  const text = '{"stdout":"this is file content","stderr":""}';
  api.load = async () => ({...conversation(), activities: [{turnId:"file",assistantMessageIndex:1,records:[{
    sequence:0,kind:"toolResult",tool:"read_execution",arguments:null,outcome:"succeeded",summary:"Selected output",createdAt:metadata.updatedAt,
    details:JSON.stringify({success:true,result:{execution:{execution_id:"owned",tool:"read_file",status:"succeeded"},text,format:"json",complete_result:true,truncated:false,retention_loss:false,error:null}}),
  }]}]});
  const {root,store}=setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  expect(root.querySelector("[data-activity] .tool-terminal-output")!.textContent).toBe(text);
});

test("open Activity survives toggling the sidebar", async () => {
  const api = new ViewApi();
  api.load = async () => ({...conversation(), activities: [{turnId:"review", assistantMessageIndex:1, records:[{
    sequence:0,kind:"toolResult",tool:"read_file",arguments:'{"path":"a.txt"}',outcome:"succeeded",summary:"Read a.txt",details:"file contents",createdAt:metadata.updatedAt,
  }]}]});
  const {root,store} = setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const activity = root.querySelector<HTMLDetailsElement>("[data-activity]")!;
  activity.open = true;
  const output = activity.querySelector<HTMLPreElement>(".tool-terminal-output")!;
  output.scrollTop = 25;
  output.scrollLeft = 15;
  output.focus();
  // jsdom has no layout; model Chromium resetting nested offsets on disconnect.
  const transcript = root.querySelector<HTMLElement>("[data-messages]")!;
  const replaceChildren = transcript.replaceChildren.bind(transcript);
  vi.spyOn(transcript, "replaceChildren").mockImplementation((...nodes) => {
    replaceChildren(...nodes);
    output.scrollTop = 0;
    output.scrollLeft = 0;
  });
  root.querySelector<HTMLButtonElement>("[data-sidebar-toggle]")!.click();
  expect(root.querySelector<HTMLDetailsElement>("[data-activity]")!.open).toBe(true);
  expect(root.querySelector("[data-activity] .tool-terminal-output")).toBe(output);
  expect(output.scrollTop).toBe(25);
  expect(output.scrollLeft).toBe(15);
  expect(document.activeElement).toBe(output);
  activity.open = false;
  root.querySelector<HTMLButtonElement>("[data-sidebar-toggle]")!.click();
  expect(root.querySelector<HTMLDetailsElement>("[data-activity]")!.open).toBe(false);
});


test("Activity disclosure state is isolated even when chats share activity arrays", async () => {
  const api=new ViewApi();
  const records: ActivityRecord[]=[{sequence:0,kind:"toolResult",tool:"read_file",arguments:null,outcome:"succeeded",summary:"Read file",details:"shared-output",createdAt:metadata.updatedAt}];
  const other={...metadata,id:"00000000-0000-4000-8000-000000000002",title:"Other chat"};
  api.list=Promise.resolve([metadata,other]);
  api.load=async id=>({...conversation(),metadata:id===metadata.id?metadata:other,activities:[{turnId:"shared",assistantMessageIndex:1,records}]});
  const {root,store}=setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const first=root.querySelector<HTMLDetailsElement>("[data-activity]")!; first.open=true;
  await store.selectConversation(other.id);
  const second=root.querySelector<HTMLDetailsElement>("[data-activity]")!;
  expect(second.open).toBe(false); expect(second).not.toBe(first);
});

test("Markdown data attributes cannot redirect Activity to another turn", async () => {
  const api=new ViewApi();
  const records=(details:string): ActivityRecord[]=>[{sequence:0,kind:"toolResult",tool:"read_file",arguments:null,outcome:"succeeded",summary:"Read file",details,createdAt:metadata.updatedAt}];
  api.load=async()=>({...conversation(),messages:[
    {role:"user",content:"one",createdAt:metadata.createdAt},
    {role:"assistant",content:'<p data-message-role="assistant">tagged one</p><p data-message-role="assistant">tagged two</p>',createdAt:metadata.updatedAt},
    {role:"user",content:"two",createdAt:metadata.updatedAt},
    {role:"assistant",content:"second reply",createdAt:metadata.updatedAt},
    {role:"user",content:"three",createdAt:metadata.updatedAt},
    {role:"assistant",content:"third reply",createdAt:metadata.updatedAt},
  ],activities:[
    {turnId:"first",assistantMessageIndex:1,records:records("first-output")},
    {turnId:"second",assistantMessageIndex:3,records:records("second-output")},
    {turnId:"third",assistantMessageIndex:5,records:records("third-output")},
  ]});
  const {root,store}=setup(api); await store.initialize(); await store.selectConversation(metadata.id);
  const activities=[...root.querySelectorAll<HTMLDetailsElement>("[data-activity]")];
  activities[1].open=true; activities[2].open=true;
  root.querySelector<HTMLButtonElement>("[data-sidebar-toggle]")!.click();
  const after=[...root.querySelectorAll<HTMLDetailsElement>("[data-activity]")];
  expect(after.map(activity=>activity.querySelector(".tool-terminal-output")?.textContent)).toEqual(["first-output","second-output","third-output"]);
  expect(after[1].open).toBe(true); expect(after[2].open).toBe(true);
});
