import nativeWireEvents from "./test-fixtures/live-chat-events.json";
import { EmptySkillsApi } from "./skills-api.test-support";
import { taskFixtures } from "./task-fixtures.test-support";
import { expect, test } from "vitest";

import type { AtlasApi } from "./atlas-api";
import { ChatStore, groupConversations } from "./chat-state";
import type {
  Conversation,
  ConversationAskResult,
  ConversationMetadata,
  SaveSettingsInput,
  SettingsView,
  ChatEvent,
  ActivityRecord,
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

const first: ConversationMetadata = {
  id: "00000000-0000-4000-8000-000000000001",
  title: "First",
  titleAttempted: true,
  createdAt: "2026-10-04T10:00:00Z",
  updatedAt: "2026-10-04T10:00:01Z",
  messageCount: 2,
  workspace,
  permissionMode: "ask",
};

const second: ConversationMetadata = {
  id: "00000000-0000-4000-8000-000000000002",
  title: "Second",
  titleAttempted: true,
  createdAt: "2026-10-04T11:00:00Z",
  updatedAt: "2026-10-04T11:00:01Z",
  messageCount: 2,
  workspace: { path: "/work/second", name: "second" },
  permissionMode: "workspace",
};

function savedConversation(metadata: ConversationMetadata): Conversation {
  return {
    metadata,
    messages: [
      { role: "user", content: `${metadata.title} question`, createdAt: metadata.createdAt },
      {
        role: "assistant",
        content: `${metadata.title} answer`,
        createdAt: metadata.updatedAt,
      },
    ],
  };
}

const thinkingActivity: ActivityRecord = {
  sequence: 0,
  kind: "status",
  tool: null,
  arguments: null,
  outcome: null,
  summary: "Thinking",
  details: null,
  createdAt: "2026-10-04T10:00:00Z",
};

class FakeApi extends EmptySkillsApi implements AtlasApi {
  listMcpConnections = async () => [];
  connectMcpServer = async (_server: string) => {};
  disconnectMcpServer = async (_server: string) => {};
  cancelMcpConnection = async (_server: string) => {};
  async listTasks() { return taskFixtures; }
  async runTask(taskId: string, _args: Record<string, unknown>, id: string | null, onEvent: (event: ChatEvent) => void): Promise<import("./types").TaskResult> {
    return {taskId, outcome: {kind: "compaction", result: await this.compactConversation(id!, onEvent)}};
  }
  async cancelCompaction(_id: string): Promise<void> {}
  async compactConversation(_id: string, _onEvent: (event: import("./types").ChatEvent) => void): Promise<import("./types").CompactionResult> { return { memory: null, message: "No older messages" }; }
  listCalls = 0;
  loadCalls: string[] = [];
  askCalls: Array<{
    prompt: string;
    conversationId: string | null;
    workspacePath: string | null;
  }> = [];
  askPermissionModes: PermissionMode[] = [];
  eventSinks: Array<(event: ChatEvent) => void> = [];
  renameCalls: Array<{ id: string; title: string }> = [];
  deleteCalls: string[] = [];
  conversations: ConversationMetadata[] = [];
  loads = new Map<string, () => Promise<Conversation>>();
  asks: Array<
    (
      prompt: string,
      conversationId: string | null,
      workspacePath: string | null,
      onDelta: (text: string) => void,
    ) => Promise<ConversationAskResult>
  > = [];
  rename: (id: string, title: string) => Promise<ConversationMetadata> = async (
    id,
    title,
  ) => ({ ...this.conversations.find((item) => item.id === id)!, title });
  remove: (id: string) => Promise<void> = async () => {};
  settings: SettingsView = settings;
  chosenWorkspace: string | null = workspace.path;
  savedSettings: SaveSettingsInput[] = [];
  selectedModels: string[] = [];
  models = [
    { id: "deepseek-flash", name: "DeepSeek Flash" },
    { id: "deepseek-v4-pro", name: "DeepSeek V4 Pro" },
  ];
  listModelCalls = 0;
  assignments: Array<{ id: string; path: string }> = [];
  permissionUpdates: Array<{ id: string; permissionMode: PermissionMode }> = [];
  approvalResolutions: Array<{ id: string; allow: boolean }> = [];
  approvalCancellations = 0;
  chooseCalls = 0;
  validateCalls: string[] = [];
  save: (input: SaveSettingsInput) => Promise<SettingsView> = async () => this.settings;
  loadSettingsResult: () => Promise<SettingsView> = async () => this.settings;
  assign: (id: string, path: string) => Promise<ConversationMetadata> = async (
    id,
    path,
  ) => {
    const existing = this.conversations.find((item) => item.id === id) ?? first;
    return { ...existing, workspace: await this.validateWorkspace(path) };
  };

  async listConversations(): Promise<ConversationMetadata[]> {
    this.listCalls += 1;
    return this.conversations;
  }

  loadConversation(id: string): Promise<Conversation> {
    this.loadCalls.push(id);
    const load = this.loads.get(id);
    if (!load) throw new Error(`missing fake conversation: ${id}`);
    return load();
  }

  ask(
    prompt: string,
    conversationId: string | null,
    workspacePath: string | null,
    permissionMode: PermissionMode,
    onEvent: (event: ChatEvent) => void,
  ): Promise<ConversationAskResult> {
    this.askCalls.push({ prompt, conversationId, workspacePath });
    this.askPermissionModes.push(permissionMode);
    this.eventSinks.push(onEvent);
    const ask = this.asks.shift();
    if (!ask) throw new Error("missing fake ask");
    return ask(prompt, conversationId, workspacePath, (text) =>
      onEvent({ event: "delta", data: { content: text } }),
    );
  }

  renameConversation(id: string, title: string): Promise<ConversationMetadata> {
    this.renameCalls.push({ id, title });
    return this.rename(id, title);
  }

  deleteConversation(id: string): Promise<void> {
    this.deleteCalls.push(id);
    return this.remove(id);
  }

  async loadSettings(): Promise<SettingsView> {
    return this.loadSettingsResult();
  }

  async saveSettings(input: SaveSettingsInput): Promise<SettingsView> {
    this.savedSettings.push(input);
    return this.save(input);
  }

  async listModels() {
    this.listModelCalls += 1;
    return this.models;
  }

  async setModel(model: string) {
    this.selectedModels.push(model);
    return { ...this.settings, model, activeModel: model };
  }

  async chooseWorkspace(): Promise<string | null> {
    this.chooseCalls += 1;
    return this.chosenWorkspace;
  }

  async validateWorkspace(path: string) {
    this.validateCalls.push(path);
    return { path, name: path.split("/").at(-1) ?? path };
  }

  async assignConversationWorkspace(id: string, path: string) {
    this.assignments.push({ id, path });
    return this.assign(id, path);
  }

  async setConversationPermissionMode(id: string, permissionMode: PermissionMode) {
    this.permissionUpdates.push({ id, permissionMode });
    const existing = this.conversations.find((item) => item.id === id) ?? first;
    return { ...existing, permissionMode };
  }

  async resolveToolApproval(id: string, allow: boolean) {
    this.approvalResolutions.push({ id, allow });
  }

  async cancelToolApprovals() {
    this.approvalCancellations += 1;
  }

  async toggleFullscreen() {
    return true;
  }
}

test("draft permission overrides stay local and new chats restore the settings default", async () => {
  const api = new FakeApi();
  api.settings = { ...settings, defaultPermissionMode: "workspace" };
  const store = new ChatStore(api);
  await store.initialize();

  expect(store.getState().activePermissionMode).toBe("workspace");
  await store.selectPermissionMode("fullAccess");
  expect(store.getState().activePermissionMode).toBe("fullAccess");
  expect(api.permissionUpdates).toEqual([]);

  await store.newChat();
  expect(store.getState().activePermissionMode).toBe("workspace");
});

test("saved chats restore and persist their own permission mode", async () => {
  const api = new FakeApi();
  api.conversations = [second];
  api.loads.set(second.id, async () => savedConversation(second));
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(second.id);

  expect(store.getState().activePermissionMode).toBe("workspace");
  await store.selectPermissionMode("fullAccess");

  expect(api.permissionUpdates).toEqual([
    { id: second.id, permissionMode: "fullAccess" },
  ]);
  expect(store.getState().activePermissionMode).toBe("fullAccess");
});

test("legacy saved chats fall back to ask instead of the settings default", async () => {
  const api = new FakeApi();
  const legacy = { ...second, permissionMode: null };
  api.settings = { ...settings, defaultPermissionMode: "fullAccess" };
  api.conversations = [legacy];
  api.loads.set(legacy.id, async () => savedConversation(legacy));
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(legacy.id);

  expect(store.getState().activePermissionMode).toBe("ask");
});

test("approval and tool events are scoped to the active ask", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("remove note");
  const sending = store.send();
  await Promise.resolve();
  const sink = api.eventSinks[0]!;

  sink({
    event: "toolRequested",
    data: { sequence: 0, tool: "delete_file", arguments: '{"path":"note.txt"}' },
  });
  sink({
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
  expect(store.getState().pendingApproval?.id).toBe("approval-1");
  expect(store.getState().toolActivity[0]).toMatchObject({ status: "waiting" });

  await store.resolveToolApproval(false);
  expect(api.approvalResolutions).toEqual([{ id: "approval-1", allow: false }]);
  expect(store.getState().pendingApproval).toBeNull();

  sink({
    event: "toolDenied",
    data: { sequence: 0, tool: "delete_file", summary: "delete_file was denied" },
  });
  expect(store.getState().toolActivity[0]).toMatchObject({ status: "denied" });
  pending.resolve(result(first, "Denied", true));
  await sending;
  expect(api.askPermissionModes).toEqual(["ask"]);
  sink({
    event: "approvalRequested",
    data: {
      sequence: 0,
      request: {
        id: "stale",
        tool: "delete_file",
        arguments: "{}",
        reason: "stale",
      },
    },
  });
  expect(store.getState().pendingApproval).toBeNull();
});

test("leaving a pending approval preserves the background request", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("remove note");
  const sending = store.send();
  await Promise.resolve();
  api.eventSinks[0]!({
    event: "approvalRequested",
    data: {
      sequence: 0,
      request: {
        id: "approval-cancel",
        tool: "delete_file",
        arguments: "{}",
        reason: "deletes data",
      },
    },
  });

  await store.newChat();
  expect(api.approvalCancellations).toBe(0);
  expect(store.getState().messages).toEqual([]);
  expect(store.getState().activeConversationId).toBeNull();

  pending.reject(new Error("tool approval was cancelled"));
  await sending;
  expect(store.getState().messages).toEqual([]);
});

test("activity events update repeated tools by sequence and canonicalize on success", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("search twice");
  const sending = store.send();
  await Promise.resolve();
  const sink = api.eventSinks[0]!;

  sink({ event: "runtimeStatus", data: { status: "thinking" } });
  sink({
    event: "toolRequested",
    data: { sequence: 0, tool: "search_files", arguments: '{"query":"one"}' },
  });
  sink({ event: "toolStarted", data: { sequence: 0, tool: "search_files" } });
  sink({
    event: "toolRequested",
    data: { sequence: 1, tool: "search_files", arguments: '{"query":"two"}' },
  });
  sink({ event: "toolStarted", data: { sequence: 1, tool: "search_files" } });
  sink({
    event: "toolFinished",
    data: {
      sequence: 0,
      tool: "search_files",
      success: true,
      summary: "first search succeeded",
      details: "first result",
    },
  });

  expect(store.getState().toolActivity).toEqual(
    expect.arrayContaining([
      expect.objectContaining({ sequence: 0, status: "succeeded" }),
      expect.objectContaining({ sequence: 1, status: "running" }),
    ]),
  );

  pending.resolve({
    answer: "Done",
    metadata: first,
    created: true,
    activities: [thinkingActivity],
    activityDurationMs: 72_000,
  });
  await sending;
  expect(store.getState().messages.at(-1)?.activity).toEqual([thinkingActivity]);
  expect(store.getState().messages.at(-1)?.activityDurationMs).toBe(72_000);
  expect(store.getState().toolActivity).toEqual([]);

  sink({ event: "runtimeStatus", data: { status: "preparingAnswer" } });
  expect(store.getState().messages.at(-1)?.activity).toEqual([thinkingActivity]);
});

test("restored activity is associated by assistant message index", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => ({
    ...savedConversation(first),
    activities: [
      {
        turnId: "turn-1",
        assistantMessageIndex: 1,
        durationMs: 72_000,
        records: [thinkingActivity],
      },
    ],
  }));
  const store = new ChatStore(api);
  await store.initialize();

  await store.selectConversation(first.id);

  expect(store.getState().messages[1].activity).toEqual([thinkingActivity]);
  expect(store.getState().messages[1].activityDurationMs).toBe(72_000);
  expect(store.getState().messages[0].activity).toBeUndefined();
});

test("failed request keeps transient activity until the next chat action", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("fail after search");
  const sending = store.send();
  await Promise.resolve();
  api.eventSinks[0]!({ event: "runtimeStatus", data: { status: "thinking" } });
  pending.reject(new Error("model failed"));
  await sending;

  expect(store.getState().toolActivity).toHaveLength(1);
  await store.newChat();
  expect(store.getState().toolActivity).toEqual([]);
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

function result(metadata: ConversationMetadata, answer: string, created: boolean) {
  return { answer, metadata, created } satisfies ConversationAskResult;
}

test("new chat never calls the backend", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  const store = new ChatStore(api);
  await store.initialize();

  await store.newChat();

  expect(api.listCalls).toBe(1);
  expect(api.loadCalls).toEqual([]);
  expect(api.askCalls).toEqual([]);
  expect(store.getState().activeConversationId).toBeNull();
  expect(store.getState().messages).toEqual([]);
});

test("first success adopts the returned id and sidebar metadata", async () => {
  const api = new FakeApi();
  api.asks.push(async (_prompt, _id, _workspace, onDelta) => {
    onDelta("Hello");
    onDelta(" desktop");
    return result(first, "Hello desktop", true);
  });
  const store = new ChatStore(api);
  await store.chooseWorkspaceForDraft();
  store.setDraft("  hello  ");

  await store.send();

  const state = store.getState();
  expect(api.askCalls).toEqual([
    { prompt: "hello", conversationId: null, workspacePath: workspace.path },
  ]);
  expect(state.activeConversationId).toBe(first.id);
  expect(state.conversations).toEqual([first]);
  expect(state.messages.map(({ role, content, delivery }) => ({ role, content, delivery }))).toEqual([
    { role: "user", content: "hello", delivery: "saved" },
    { role: "assistant", content: "Hello desktop", delivery: "saved" },
  ]);
  expect(state.status).toBe("idle");
});

test("failed first send stays unsaved, marks partial failed, and restores prompt", async () => {
  const api = new FakeApi();
  api.asks.push(async (_prompt, _id, _workspace, onDelta) => {
    onDelta("partial");
    throw new Error("provider missing");
  });
  const store = new ChatStore(api);
  await store.chooseWorkspaceForDraft();
  store.setDraft("hello");

  await store.send();

  const state = store.getState();
  expect(state.activeConversationId).toBeNull();
  expect(state.draftText).toBe("hello");
  expect(state.status).toBe("error");
  expect(state.errorMessage).toBe("provider missing");
  expect(state.messages[1]).toMatchObject({
    role: "assistant",
    content: "partial",
    delivery: "failed",
  });
});

test("failed send preserves a new draft typed while the request is pending", async () => {
  const api = new FakeApi();
  const asking = deferred<ConversationAskResult>();
  api.asks.push(async () => asking.promise);
  const store = new ChatStore(api);
  await store.chooseWorkspaceForDraft();
  store.setDraft("original request");

  const sending = store.send();
  store.setDraft("new draft typed during streaming");
  asking.reject(new Error("provider failed"));
  await sending;

  expect(store.getState().draftText).toBe("new draft typed during streaming");
});

test("retry removes the previous failed attempt", async () => {
  const api = new FakeApi();
  api.asks.push(async (_prompt, _id, _workspace, onDelta) => {
    onDelta("partial");
    throw new Error("temporary failure");
  });
  api.asks.push(async (_prompt, _id, _workspace, onDelta) => {
    onDelta("complete");
    return result(first, "complete", true);
  });
  const store = new ChatStore(api);
  await store.chooseWorkspaceForDraft();
  store.setDraft("hello");
  await store.send();

  await store.send();

  expect(store.getState().messages.map((message) => message.content)).toEqual([
    "hello",
    "complete",
  ]);
  expect(store.getState().messages.every((message) => message.delivery === "saved")).toBe(true);
});

test("continue keeps the id and moves updated metadata to the top", async () => {
  const api = new FakeApi();
  api.conversations = [second, first];
  api.loads.set(first.id, async () => savedConversation(first));
  const updated = { ...first, updatedAt: "2026-10-04T12:00:00Z", messageCount: 4 };
  api.asks.push(async (_prompt, _id, _workspace, onDelta) => {
    onDelta("next answer");
    return result(updated, "next answer", false);
  });
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  store.setDraft("next question");

  await store.send();

  expect(api.askCalls).toEqual([
    { prompt: "next question", conversationId: first.id, workspacePath: null },
  ]);
  expect(store.getState().activeConversationId).toBe(first.id);
  expect(store.getState().conversations.map((item) => item.id)).toEqual([first.id, second.id]);
  expect(store.getState().messages).toHaveLength(4);
});

test("rename and delete commit state only after success", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  api.rename = async () => {
    throw new Error("rename failed");
  };

  await store.renameActive("  Renamed  ");
  expect(store.getState().conversations[0].title).toBe("First");
  expect(api.renameCalls[0]).toEqual({ id: first.id, title: "Renamed" });

  api.rename = async (_id, title) => ({ ...first, title });
  await store.renameActive("Renamed");
  expect(store.getState().conversations[0].title).toBe("Renamed");

  api.remove = async () => {
    throw new Error("delete failed");
  };
  await store.deleteActive();
  expect(store.getState().activeConversationId).toBe(first.id);

  api.remove = async () => {};
  await store.deleteActive();
  expect(store.getState().activeConversationId).toBeNull();
  expect(store.getState().conversations).toEqual([]);
});

test("missing provider keeps CRUD and retry available", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  api.asks.push(async () => {
    throw new Error("DEEPSEEK_API_KEY is required");
  });
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  store.setDraft("hello");
  await store.send();

  api.rename = async (_id, title) => ({ ...first, title });
  await store.renameActive("Still editable");

  expect(store.getState().conversations[0].title).toBe("Still editable");
  expect(store.getState().draftText).toBe("hello");
});

test("latest conversation selection wins when loads resolve out of order", async () => {
  const api = new FakeApi();
  api.conversations = [first, second];
  const firstLoad = deferred<Conversation>();
  const secondLoad = deferred<Conversation>();
  api.loads.set(first.id, () => firstLoad.promise);
  api.loads.set(second.id, () => secondLoad.promise);
  const store = new ChatStore(api);
  await store.initialize();

  const selectingFirst = store.selectConversation(first.id);
  const selectingSecond = store.selectConversation(second.id);
  secondLoad.resolve(savedConversation(second));
  await selectingSecond;
  firstLoad.resolve(savedConversation(first));
  await selectingFirst;

  expect(store.getState().activeConversationId).toBe(second.id);
  expect(store.getState().messages[0].content).toBe("Second question");
});

test("late delta after settlement is ignored", async () => {
  const api = new FakeApi();
  let emit!: (text: string) => void;
  api.asks.push(async (_prompt, _id, _workspace, onDelta) => {
    emit = onDelta;
    onDelta("complete");
    return result(first, "complete", true);
  });
  const store = new ChatStore(api);
  await store.chooseWorkspaceForDraft();
  store.setDraft("hello");
  await store.send();

  emit(" late");

  expect(store.getState().messages.at(-1)?.content).toBe("complete");
});

test("startup listing does not interrupt an ask that starts while it is pending", async () => {
  const api = new FakeApi();
  const listing = deferred<ConversationMetadata[]>();
  api.listConversations = () => listing.promise;
  const asking = deferred<ConversationAskResult>();
  let emit!: (text: string) => void;
  api.asks.push(async (_prompt, _id, _workspace, onDelta) => {
    emit = onDelta;
    return asking.promise;
  });
  const store = new ChatStore(api);
  await store.chooseWorkspaceForDraft();

  const initializing = store.initialize();
  store.setDraft("hello");
  const sending = store.send();
  expect(store.getState().status).toBe("streaming");

  listing.resolve([second]);
  await initializing;
  expect(store.getState().status).toBe("streaming");
  emit("still streaming");
  expect(store.getState().messages.at(-1)?.content).toBe("still streaming");

  asking.resolve(result(first, "still streaming", true));
  await sending;
});

test("a completed delete cannot erase a newer draft", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  const deleting = deferred<void>();
  api.remove = () => deleting.promise;
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);

  const pendingDelete = store.deleteActive();
  await store.newChat();
  store.setDraft("new work");
  deleting.resolve();
  await pendingDelete;

  expect(store.getState().activeConversationId).toBeNull();
  expect(store.getState().draftText).toBe("new work");
  expect(store.getState().conversations).toEqual([]);
});

test("initialization_uses_automatic_workspace_without_picker", async () => {
  const api = new FakeApi();
  api.listConversations = async () => {
    throw new Error("list unavailable");
  };
  const store = new ChatStore(api);

  await store.initialize();

  expect(store.getState().listStatus).toBe("error");
  expect(store.getState().settings).toEqual(api.settings);
  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
  expect(api.chooseCalls).toBe(0);
});

test("new_chat_restores_effective_default_without_picker", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);

  await store.newChat();

  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
  expect(api.chooseCalls).toBe(0);
  expect(store.getState().activeConversationId).toBeNull();
});

test("send is blocked until a workspace is selected", async () => {
  const api = new FakeApi();
  const store = new ChatStore(api);
  store.setDraft("inspect this repo");

  await store.send();

  expect(api.askCalls).toEqual([]);
  expect(store.getState().errorMessage).toContain("workspace");
  expect(store.getState().draftText).toBe("inspect this repo");
});

test("legacy_conversation_uses_default_until_successful_assignment", async () => {
  const api = new FakeApi();
  const legacy = { ...first, workspace: null };
  api.conversations = [legacy];
  api.loads.set(legacy.id, async () => savedConversation(legacy));
  const assigned = { ...legacy, workspace: automaticWorkspace, messageCount: 4 };
  api.asks.push(async () => result(assigned, "next answer", false));
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(legacy.id);
  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
  store.setDraft("continue");

  await store.send();

  expect(api.askCalls).toEqual([
    { prompt: "continue", conversationId: legacy.id, workspacePath: null },
  ]);
  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
  expect(store.getState().conversations[0]).toEqual(assigned);
});

test("late_settings_do_not_override_a_selected_workspace", async () => {
  const api = new FakeApi();
  const loadingSettings = deferred<SettingsView>();
  api.loadSettingsResult = () => loadingSettings.promise;
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  const store = new ChatStore(api);

  const initializing = store.initialize();
  await Promise.resolve();
  await store.selectConversation(first.id);
  loadingSettings.resolve(settings);
  await initializing;

  expect(store.getState().activeConversationId).toBe(first.id);
  expect(store.getState().activeWorkspace).toEqual(workspace);
});

test("delayed_settings_supply_the_default_to_a_selected_legacy_conversation", async () => {
  const api = new FakeApi();
  const loadingSettings = deferred<SettingsView>();
  api.loadSettingsResult = () => loadingSettings.promise;
  const legacy = { ...first, workspace: null };
  api.conversations = [legacy];
  api.loads.set(legacy.id, async () => savedConversation(legacy));
  const store = new ChatStore(api);

  const initializing = store.initialize();
  await Promise.resolve();
  await store.selectConversation(legacy.id);
  expect(store.getState().activeWorkspace).toBeNull();
  loadingSettings.resolve(settings);
  await initializing;

  expect(store.getState().activeConversationId).toBe(legacy.id);
  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
});

test("renaming_a_legacy_conversation_preserves_its_effective_default", async () => {
  const api = new FakeApi();
  const legacy = { ...first, workspace: null };
  api.conversations = [legacy];
  api.loads.set(legacy.id, async () => savedConversation(legacy));
  api.rename = async (_id, title) => ({ ...legacy, title });
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(legacy.id);

  await store.renameActive("Renamed legacy");

  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
  expect(store.getState().conversations[0].workspace).toBeNull();
});

test("deleting_or_resetting_keeps_saved_conversation_workspace_authoritative", async () => {
  const api = new FakeApi();
  api.settings = {
    ...settings,
    defaultWorkspace: automaticWorkspace,
    defaultWorkspaceAutomatic: false,
  };
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  api.save = async () => settings;
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  store.openSettings();
  store.updateSettingsDraft({ defaultWorkspace: null });

  await store.saveSettings();

  expect(store.getState().activeConversationId).toBe(first.id);
  expect(store.getState().activeWorkspace).toEqual(workspace);
  expect(api.savedSettings.at(-1)?.defaultWorkspacePath).toBeNull();

  await store.deleteActive();
  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
});

test("saving_a_new_default_refreshes_an_active_legacy_conversation", async () => {
  const api = new FakeApi();
  const legacy = { ...first, workspace: null };
  const customDefault = { path: "/work/custom", name: "custom" };
  api.conversations = [legacy];
  api.loads.set(legacy.id, async () => savedConversation(legacy));
  api.save = async () => ({
    ...settings,
    defaultWorkspace: customDefault,
    defaultWorkspaceAutomatic: false,
  });
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(legacy.id);
  store.openSettings();
  store.updateSettingsDraft({ defaultWorkspace: customDefault });

  await store.saveSettings();

  expect(store.getState().activeConversationId).toBe(legacy.id);
  expect(store.getState().activeWorkspace).toEqual(customDefault);
});

test("send stays blocked for the full workspace assignment", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  api.chosenWorkspace = second.workspace!.path;
  const assignment = deferred<ConversationMetadata>();
  api.assign = () => assignment.promise;
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  store.setDraft("run in the selected folder");

  const changing = store.changeActiveWorkspace();
  expect(store.getState().workspaceBusy).toBe(true);
  await store.send();

  expect(api.askCalls).toEqual([]);
  assignment.resolve({ ...first, workspace: second.workspace });
  await changing;
  expect(store.getState().workspaceBusy).toBe(false);
  expect(store.getState().activeWorkspace).toEqual(second.workspace);
});

test("workspace groups and members are ordered by their newest conversation", () => {
  const newestFirstWorkspace = {
    ...first,
    id: "00000000-0000-4000-8000-000000000003",
    updatedAt: "2026-10-04T13:00:00Z",
  };
  const olderSameWorkspace = { ...first, updatedAt: "2026-10-04T09:00:00Z" };
  const unassigned = { ...second, workspace: null };

  const groups = groupConversations([olderSameWorkspace, unassigned, newestFirstWorkspace]);

  expect(groups.map((group) => group.key)).toEqual([workspace.path, "__unassigned__"]);
  expect(groups[0].conversations.map((item) => item.id)).toEqual([
    newestFirstWorkspace.id,
    olderSameWorkspace.id,
  ]);
});

test("settings cancel discards edits while failure keeps them and success uses masked view", async () => {
  const api = new FakeApi();
  const store = new ChatStore(api);
  await store.initialize();
  store.openSettings();
  store.updateSettingsDraft({ model: "edited-model", apiKey: "" });
  store.cancelSettings();
  expect(store.getState().settingsDraft).toBeNull();
  expect(store.getState().settings?.model).toBe("deepseek-flash");

  store.openSettings();
  store.updateSettingsDraft({ model: "edited-model", apiKey: "" });
  api.save = async () => {
    throw new Error("save failed");
  };
  await store.saveSettings();
  expect(store.getState().screen).toBe("settings");
  expect(store.getState().settingsDraft?.model).toBe("edited-model");
  expect(api.savedSettings.at(-1)?.apiKey).toBeNull();

  const returned = {
    ...settings,
    apiKeySource: "settings" as const,
    model: "edited-model",
    activeModel: "edited-model",
  };
  api.save = async () => returned;
  await store.saveSettings();
  expect(store.getState().screen).toBe("chat");
  expect(store.getState().settings).toEqual(returned);
  expect(store.getState().settingsDraft).toBeNull();
});

test("Back to chat preserves settings category, private drafts and the owning chat", async () => {
  const api = new FakeApi();
  const store = new ChatStore(api);
  await store.initialize();
  const owner = store.getState().activeSessionId;
  store.setDraft("Keep this conversation draft");
  store.openSettings();
  expect(store.hasSettingsChanges()).toBe(false);
  store.updateSettingsDraft({apiKey: "unsaved-private-key", baseUrl: "https://other.example/v1"});
  store.selectSettingsSection("workspace");
  expect(store.hasSettingsChanges()).toBe(true);
  store.backToChat();
  expect(store.getState().screen).toBe("chat");
  expect(store.getState().activeSessionId).toBe(owner);
  expect(store.getState().draftText).toBe("Keep this conversation draft");
  expect(api.savedSettings).toEqual([]);
  store.openSettings();
  expect(store.getState().settingsSection).toBe("workspace");
  expect(store.getState().settingsDraft?.apiKey).toBe("unsaved-private-key");
  expect(store.getState().settingsDraft?.baseUrl).toBe("https://other.example/v1");
});

test("Discard explicitly resets Settings edits without leaving the selected page", async () => {
  const api = new FakeApi();
  const store = new ChatStore(api);
  await store.initialize(); store.openSettings();
  store.updateSettingsDraft({apiKey:"unsaved-private-key", defaultPermissionMode:"fullAccess"});
  store.selectSettingsSection("permissions");
  store.discardSettingsChanges();
  expect(store.getState().screen).toBe("settings");
  expect(store.getState().settingsSection).toBe("permissions");
  expect(store.getState().settingsDraft?.apiKey).toBe("");
  expect(store.getState().settingsDraft?.defaultPermissionMode).toBe("ask");
  expect(store.hasSettingsChanges()).toBe(false);
  expect(api.savedSettings).toEqual([]);
});

test("Settings page Save stays on that page and replaces private edits with the masked result", async () => {
  const api = new FakeApi();
  api.save = async input => ({...settings, model:input.model, activeModel:input.model, apiKeySource:"settings"});
  const store = new ChatStore(api);
  await store.initialize(); store.openSettings();
  store.selectSettingsSection("permissions");
  store.updateSettingsDraft({model:"manual-model",apiKey:"unsaved-private-key"});
  await store.saveSettings({stayInSettings:true});
  expect(store.getState().screen).toBe("settings");
  expect(store.getState().settingsSection).toBe("permissions");
  expect(store.getState().settingsDraft?.apiKey).toBe("");
  expect(store.getState().settingsDraft?.model).toBe("manual-model");
  expect(store.hasSettingsChanges()).toBe(false);
});

test("successful settings save loads available models for the chat picker", async () => {
  const api = new FakeApi();
  const store = new ChatStore(api);
  await store.initialize();
  store.openSettings();
  api.save = async () => ({ ...settings, apiKeySource: "settings" as const });

  await store.saveSettings();

  expect(api.listModelCalls).toBe(1);
  expect(store.getState().availableModels).toEqual(api.models);
  expect(store.getState().modelListStatus).toBe("idle");
});

test("selecting a chat model saves it globally before applying it", async () => {
  const api = new FakeApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  api.save = async (input) => ({
    ...api.settings,
    model: input.model,
    activeModel: input.model,
  });
  const store = new ChatStore(api);
  await store.initialize();

  await store.selectModel("deepseek-v4-pro");

  expect(api.selectedModels).toEqual(["deepseek-v4-pro"]);
  expect(api.savedSettings).toEqual([]);
  expect(store.getState().settings?.model).toBe("deepseek-v4-pro");
  expect(store.getState().settings?.activeModel).toBe("deepseek-v4-pro");
});

test("model discovery failure keeps the configured model and can retry", async () => {
  const api = new FakeApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  let failing = true;
  api.listModels = async () => {
    api.listModelCalls += 1;
    if (failing) throw new Error("model catalog unavailable");
    return api.models;
  };
  const store = new ChatStore(api);

  await store.initialize();
  expect(store.getState().modelListStatus).toBe("error");
  expect(store.getState().modelListErrorMessage).toBe("model catalog unavailable");
  expect(store.getState().modelListRetryAvailable).toBe(true);
  expect(store.getState().availableModels).toEqual([
    { id: "deepseek-flash", name: "deepseek-flash" },
  ]);

  failing = false;
  await store.retryModels();
  expect(api.listModelCalls).toBe(2);
  expect(store.getState().availableModels).toEqual(api.models);
  expect(store.getState().modelListErrorMessage).toBeNull();
  expect(store.getState().modelListRetryAvailable).toBe(false);
});

test("model save failure reports the error without offering discovery retry", async () => {
  const api = new FakeApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  api.setModel = async () => {
    throw new Error("model save failed");
  };
  const store = new ChatStore(api);
  await store.initialize();

  await store.selectModel("deepseek-v4-pro");

  expect(store.getState().modelListErrorMessage).toBe("model save failed");
  expect(store.getState().modelListRetryAvailable).toBe(false);
});

test("sending waits until a selected model has been persisted", async () => {
  const api = new FakeApi();
  api.settings = { ...settings, apiKeySource: "settings" };
  const pending = deferred<SettingsView>();
  api.setModel = async (model) => {
    api.selectedModels.push(model);
    return pending.promise;
  };
  const store = new ChatStore(api);
  await store.initialize();
  const selecting = store.selectModel("deepseek-v4-pro");
  store.setDraft("use the new model");

  await store.send();

  expect(api.askCalls).toEqual([]);
  expect(store.getState().draftText).toBe("use the new model");
  pending.resolve({
    ...api.settings,
    model: "deepseek-v4-pro",
    activeModel: "deepseek-v4-pro",
  });
  await selecting;
});

test("settings open while the running chat workspace remains fixed", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(async () => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  await store.chooseWorkspaceForDraft();
  store.setDraft("hello");

  const sending = store.send();
  store.openSettings();
  await store.changeActiveWorkspace();

  expect(store.getState().screen).toBe("settings");
  expect(api.chooseCalls).toBe(1);
  pending.resolve(result(first, "answer", true));
  await sending;
});

test("separate chats stream concurrently and complete without changing selection", async () => {
  const api = new FakeApi();
  const one = deferred<ConversationAskResult>();
  const two = deferred<ConversationAskResult>();
  api.asks.push(() => one.promise, () => two.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("first task");
  const firstSession = store.getState().activeSessionId;
  const sendingOne = store.send();
  await store.newChat();
  const secondSession = store.getState().activeSessionId;
  store.setDraft("second task");
  const sendingTwo = store.send();
  expect(api.askCalls).toHaveLength(2);
  api.eventSinks[0]({ event: "delta", data: { content: "one partial" } });
  api.eventSinks[1]({ event: "delta", data: { content: "two partial" } });
  expect(store.getState().messages.at(-1)?.content).toBe("two partial");
  await store.selectSession(firstSession);
  expect(store.getState().messages.at(-1)?.content).toBe("one partial");
  two.resolve(result(second, "second complete", true));
  await sendingTwo;
  expect(store.getState().activeSessionId).toBe(firstSession);
  expect(store.getState().status).toBe("streaming");
  one.resolve(result(first, "first complete", true));
  await sendingOne;
  await store.selectConversation(second.id);
  expect(store.getState().activeSessionId).toBe(secondSession);
  expect(store.getState().messages.at(-1)?.content).toBe("second complete");
  expect(store.getState().conversations).toHaveLength(2);
  expect(api.loadCalls).toEqual([]);
});

test("background first-turn failure stays reachable and retries in its own session", async () => {
  const api = new FakeApi();
  const failed = deferred<ConversationAskResult>();
  api.asks.push(() => failed.promise, async () => result(first, "retried", true));
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("retry me");
  const owner = store.getState().activeSessionId;
  const sending = store.send();
  await store.newChat();
  store.setDraft("unrelated draft");
  failed.reject(new Error("provider unavailable"));
  await sending;
  expect(store.getState().draftText).toBe("unrelated draft");
  expect(store.getState().errorMessage).toBeNull();
  expect(store.getState().sessions.find((session) => session.id === owner)?.status).toBe("error");
  await store.selectSession(owner);
  expect(store.getState().draftText).toBe("retry me");
  expect(store.getState().errorMessage).toBe("provider unavailable");
  await store.send();
  expect(store.getState().messages.map((message) => message.content)).toEqual(["retry me", "retried"]);
});

test("approvals survive navigation and remain independent between concurrent requests", async () => {
  const api = new FakeApi();
  const one = deferred<ConversationAskResult>();
  const two = deferred<ConversationAskResult>();
  api.asks.push(() => one.promise, () => two.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("first");
  const owner = store.getState().activeSessionId;
  const sendingOne = store.send();
  await store.newChat();
  store.setDraft("second");
  const sendingTwo = store.send();
  for (const [index, id] of [[0, "allow-one"], [1, "allow-two"]] as const) {
    api.eventSinks[index]({ event: "approvalRequested", data: { sequence: 0,
      request: { id, tool: "exec_command", arguments: "{}", reason: "command" } } });
  }
  expect(store.getState().pendingApproval?.id).toBe("allow-two");
  await store.selectSession(owner);
  expect(store.getState().pendingApproval?.id).toBe("allow-one");
  await store.resolveToolApproval(false);
  expect(api.approvalResolutions).toEqual([{ id: "allow-one", allow: false }]);
  expect(api.approvalCancellations).toBe(0);
  two.reject(new Error("tool approval timed out"));
  await sendingTwo;
  expect(store.getState().pendingApproval).toBeNull();
  expect(store.getState().status).toBe("streaming");
  one.resolve(result(first, "done", true));
  await sendingOne;
});

test("switching saved chats retains drafts and prevents overlapping sends in one chat", async () => {
  const api = new FakeApi();
  api.conversations = [first, second];
  api.loads.set(first.id, async () => savedConversation(first));
  api.loads.set(second.id, async () => savedConversation(second));
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  store.setDraft("keep this draft");
  await store.selectConversation(second.id);
  store.setDraft("continue second");
  const sending = store.send();
  await store.selectConversation(first.id);
  expect(store.getState().draftText).toBe("keep this draft");
  await store.selectConversation(second.id);
  store.setDraft("next message");
  await store.send();
  expect(api.askCalls).toHaveLength(1);
  pending.resolve(result(second, "done", false));
  await sending;
  expect(store.getState().draftText).toBe("next message");
});

test("settings remain open when a background request completes", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("background task");
  const sending = store.send();
  store.openSettings();
  expect(store.getState().screen).toBe("settings");
  store.updateSettingsDraft({ historyLimit: 12 });
  pending.resolve(result(first, "done", true));
  await sending;
  expect(store.getState().screen).toBe("settings");
  expect(store.getState().settingsDraft?.historyLimit).toBe(12);
  store.cancelSettings();
  expect(store.getState().messages.at(-1)?.content).toBe("done");
});

test("settings save completing after navigation preserves the selected session", async () => {
  const api = new FakeApi();
  const saving = deferred<SettingsView>();
  api.save = () => saving.promise;
  const store = new ChatStore(api);
  await store.initialize();
  store.openSettings();
  const saved = store.saveSettings();
  await store.newChat();
  await store.chooseWorkspaceForDraft();
  store.setDraft("new task");
  saving.resolve({ ...settings, defaultWorkspace: { path: "/different", name: "different" } });
  await saved;
  expect(store.getState().draftText).toBe("new task");
  expect(store.getState().activeWorkspace).toEqual(workspace);
  expect(store.getState().settings?.defaultWorkspace?.path).toBe("/different");
});

test("background completion updates the grouped saved history", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("task");
  const sending = store.send();
  await store.newChat();
  pending.resolve(result(first, "done", true));
  await sending;
  expect(store.getState().conversationGroups[0]?.conversations[0].id).toBe(first.id);
});

test("workspace dialog cancelled by navigation does not leave its owner busy", async () => {
  const api = new FakeApi();
  const choosing = deferred<string | null>();
  api.chooseWorkspace = () => choosing.promise;
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("keep");
  const owner = store.getState().activeSessionId;
  const picking = store.chooseWorkspaceForDraft();
  await store.newChat();
  choosing.resolve(null);
  await picking;
  await store.selectSession(owner);
  expect(store.getState().workspaceBusy).toBe(false);
});

test("rename completing after navigation releases its owner and updates history", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  const pending = deferred<ConversationMetadata>();
  api.rename = () => pending.promise;
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  const renaming = store.renameActive("renamed");
  await store.newChat();
  pending.resolve({ ...first, title: "renamed" });
  await renaming;
  await store.selectConversation(first.id);
  expect(store.getState().status).toBe("idle");
  expect(store.getState().conversations[0].title).toBe("renamed");
});

test("a saved workspace assignment completing after navigation updates its owner", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  const assignment = deferred<ConversationMetadata>();
  api.assign = () => assignment.promise;
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  const changing = store.changeActiveWorkspace();
  for (let step = 0; step < 5 && api.assignments.length === 0; step++) await Promise.resolve();
  expect(api.assignments).toHaveLength(1);
  await store.newChat();
  store.setDraft("unrelated");
  assignment.resolve({ ...first, workspace: { path: "/new", name: "new" } });
  await changing;
  expect(store.getState().activeWorkspace).toEqual(automaticWorkspace);
  expect(store.getState().draftText).toBe("unrelated");
  await store.selectConversation(first.id);
  expect(store.getState().activeWorkspace?.path).toBe("/new");
  expect(store.getState().conversationGroups[0].workspace?.path).toBe("/new");
});

test("saved chats cannot send until history loads successfully", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => { throw new Error("temporary read error"); });
  api.asks.push(async () => result(first, "next answer", false));
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  store.setDraft("new question");
  await store.send();
  expect(api.askCalls).toHaveLength(0);
  expect(store.getState().errorMessage).toBe("temporary read error");
  api.loads.set(first.id, async () => savedConversation(first));
  await store.selectConversation(first.id);
  await store.send();
  expect(store.getState().messages.map((message) => message.content)).toEqual([
    "First question", "First answer", "new question", "next answer",
  ]);
});

test("latest usage stays with its chat across concurrent requests and settlement", async () => {
  const api = new FakeApi();
  const one = deferred<ConversationAskResult>();
  const two = deferred<ConversationAskResult>();
  api.asks.push(() => one.promise, () => two.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("one");
  const owner = store.getState().activeSessionId;
  const sendingOne = store.send();
  await store.newChat();
  store.setDraft("two");
  const sendingTwo = store.send();
  const usageOne = { model: "deepseek-flash", inputTokens: 1200, outputTokens: 300, totalTokens: 1500 };
  const usageTwo = { model: "deepseek-flash", inputTokens: 2000, outputTokens: 100, totalTokens: 2100 };
  api.eventSinks[0]({ event: "usage", data: { usage: usageOne } });
  api.eventSinks[1]({ event: "usage", data: { usage: usageTwo } });
  expect(store.getState().contextUsage).toEqual(usageTwo);
  await store.selectSession(owner);
  expect(store.getState().contextUsage).toEqual(usageOne);
  one.resolve({ ...result(first, "one", true), usage: usageOne });
  two.resolve({ ...result(second, "two", true), usage: usageTwo });
  await Promise.all([sendingOne, sendingTwo]);
  expect(store.getState().contextUsage).toEqual(usageOne);
  await store.selectConversation(second.id);
  expect(store.getState().contextUsage).toEqual(usageTwo);
});

test("usage restores from the latest saved turn and missing usage clears old readings", async () => {
  const api = new FakeApi();
  const reading = { model: "deepseek-flash", inputTokens: 1200, outputTokens: 300, totalTokens: 1500 };
  api.conversations = [first];
  api.loads.set(first.id, async () => ({ ...savedConversation(first), activities: [{
    turnId: "last", assistantMessageIndex: 1, records: [], usage: reading,
  }] }));
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  expect(store.getState().contextUsage).toEqual(reading);
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  store.setDraft("continue");
  const sending = store.send();
  api.eventSinks[0]({ event: "usage", data: { usage: null } });
  expect(store.getState().contextUsage).toBeNull();
  pending.resolve(result(first, "done", false));
  await sending;
  expect(store.getState().contextUsage).toBeNull();
});


test("a failed continuation clears intermediate model usage", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("task");
  const sending = store.send();
  const usage = { model: "deepseek-flash", inputTokens: 1200, outputTokens: 300, totalTokens: 1500 };
  api.eventSinks[0]({ event: "usage", data: { usage } });
  expect(store.getState().contextUsage).toEqual(usage);
  pending.reject(new Error("provider failed after a tool"));
  await sending;
  expect(store.getState().contextUsage).toBeNull();
});

test("manual compact does not add messages or call the chat model", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  let compacted = 0;
  api.settings = {...settings, apiKeySource: "settings"};
  api.compactConversation = async () => { compacted++; return { memory: null, message: "Nothing older to compact" }; };
  const store = new ChatStore(api);
  await store.initialize();
  await store.selectConversation(first.id);
  const before = store.getState().messages;
  store.setDraft("/compact");
  await store.runTask(taskFixtures[0], {});
  expect(compacted).toBe(1);
  expect(store.getState().messages).toEqual(before);
  expect(store.getState().status).toBe("idle");
});

test("manual compaction stays with its owner while another chat sends", async () => {
  const api = new FakeApi();
  api.conversations = [first];
  api.loads.set(first.id, async () => savedConversation(first));
  api.settings = {...settings, apiKeySource: "settings"};
  const pending = deferred<import("./types").CompactionResult>();
  let progress!: (event: ChatEvent) => void;
  api.compactConversation = async (_id: string, onEvent: (event: ChatEvent) => void) => { progress = onEvent; return pending.promise; };
  const store = new ChatStore(api);
  await store.initialize(); await store.selectConversation(first.id);
  const owner = store.getState().activeSessionId;
  store.setDraft("/compact"); const compacting = store.runTask(taskFixtures[0], {});
  await store.newChat(); store.setDraft("hello");
  progress({ event: "compaction", data: { progress: { completedBlocks: 1, totalBlocks: 3 } } });
  expect(store.getState().compactionProgress).toBeNull();
  expect(store.getState().draftText).toBe("hello");
  api.asks.push(async () => result(second, "Other chat answered", true));
  await store.send();
  expect(store.getState().messages.at(-1)?.content).toBe("Other chat answered");
  store.setDraft("another draft");
  pending.resolve({ memory: null, message: "Compacted" }); await compacting;
  expect(store.getState().draftText).toBe("another draft");
  await store.selectSession(owner);
  expect(store.getState().compactionMessage).toBe("Compacted");
});

test("a new request clears a previous compact notice so budget warnings remain visible", async () => {
 const api=new FakeApi();api.settings={...settings,apiKeySource:"settings"};api.conversations=[first];api.loads.set(first.id,async()=>savedConversation(first));
 const store=new ChatStore(api);await store.initialize();await store.selectConversation(first.id);
 store.setDraft("/compact");await store.runTask(taskFixtures[0], {});expect(store.getState().compactionMessage).not.toBeNull();
 const pending=deferred<ConversationAskResult>();api.asks.push(()=>pending.promise);
 store.setDraft("next");const sending=store.send();
 api.eventSinks[0]({event:"contextStatus",data:{status:{available:false,message:"Unknown model limits",estimated:false,inputTokens:null,maxTokens:null}}});
 expect(store.getState().compactionMessage).toBeNull();
 pending.resolve(result(first,"done",false));await sending;
});

test("slash text is always sent as ordinary chat without choosing a task", async () => {
  const api = new FakeApi(); let tasks = 0; api.runTask = async () => {tasks++; throw new Error("must not run");};
  const store = new ChatStore(api); await store.initialize();
  for (const draft of ["/", "/missing", "/compact extra", "/compact", "/home/user/file.rs"]) {
    api.asks.push(async () => result(first, "ordinary answer", false));
    store.setDraft(draft); await store.send();
    expect(api.askCalls.at(-1)?.prompt).toBe(draft);
    expect(store.getState().messages.at(-1)?.content).toBe("ordinary answer");
  }
  expect(tasks).toBe(0);
});

test("catalog failure permits slash text as ordinary chat and retry preserves input", async () => {
  const api = new FakeApi(); api.listTasks = async () => {throw new Error("catalog offline");};
  const store = new ChatStore(api); await store.initialize();
  api.asks.push(async () => result(first, "ordinary answer", false));
  store.setDraft("/compact"); await store.send();
  expect(api.askCalls[0].prompt).toBe("/compact"); expect(store.getState().errorMessage).toBeNull();
  store.setDraft("keep draft"); api.listTasks = async () => taskFixtures;
  await store.retryTasks(); expect(store.getState().draftText).toBe("keep draft");
  expect(store.getState().taskCatalogStatus).toBe("ready");
});

test("catalog retry ignores older responses", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const old = deferred<import("./types").TaskDescriptor[]>();
  api.listTasks = () => old.promise; const pending = store.retryTasks();
  api.listTasks = async () => []; await store.retryTasks(); old.resolve(taskFixtures); await pending;
  expect(store.getState().tasks).toEqual([]);
});

test("task failure restores its owner command without overwriting newer draft", async () => {
  const api = new FakeApi(); api.settings = {...settings, apiKeySource: "settings"};
  api.conversations = [first]; api.loads.set(first.id, async () => savedConversation(first));
  const store = new ChatStore(api); await store.initialize(); await store.selectConversation(first.id);
  api.runTask = async () => { throw new Error("task failed"); };
  store.setDraft("/COMPACT"); await store.runTask(taskFixtures[0], {});
  expect(store.getState().draftText).toBe("/COMPACT");
  const pending = deferred<import("./types").TaskResult>(); api.runTask = () => pending.promise;
  const running = store.runTask(taskFixtures[0], {}); store.setDraft("new words"); pending.reject(new Error("failed")); await running;
  expect(store.getState().draftText).toBe("new words");
});

test("manual task cancellation preserves prior memory and restores command", async () => {
  const api = new FakeApi(); api.settings = {...settings, apiKeySource: "settings"};
  api.conversations = [first]; api.loads.set(first.id, async () => savedConversation(first));
  const pending = deferred<import("./types").TaskResult>();
  api.runTask = () => pending.promise; let cancelId = "";
  api.cancelCompaction = async (id: string) => {cancelId = id; pending.reject(new Error("Compaction cancelled"));};
  const store = new ChatStore(api); await store.initialize(); await store.selectConversation(first.id);
  const before = store.getState().messages;
  store.setDraft("/compact"); const running = store.runTask(taskFixtures[0], {}); await store.cancelCompaction(); await running;
  expect(cancelId).toBe(first.id); expect(store.getState().draftText).toBe("/compact");
  expect(store.getState().messages).toEqual(before); expect(store.getState().compactionProgress).toBeNull();
});

test("a delayed cancellation error stays with its initiating chat", async () => {
  const api = new FakeApi(); api.settings = {...settings, apiKeySource: "settings"};
  api.conversations = [first]; api.loads.set(first.id, async () => savedConversation(first));
  const task = deferred<import("./types").TaskResult>(); api.runTask = () => task.promise;
  const cancel = deferred<void>(); api.cancelCompaction = () => cancel.promise;
  const store = new ChatStore(api); await store.initialize(); await store.selectConversation(first.id);
  const owner = store.getState().activeSessionId;
  store.setDraft("/compact"); const running = store.runTask(taskFixtures[0], {}); const cancelling = store.cancelCompaction();
  await store.newChat(); store.setDraft("other draft");
  cancel.reject(new Error("cancel failed")); await cancelling;
  expect(store.getState().errorMessage).toBeNull(); expect(store.getState().draftText).toBe("other draft");
  await store.selectSession(owner); expect(store.getState().errorMessage).toBe("cancel failed");
  task.resolve({taskId: "conversation.compact", outcome: {kind: "compaction", result: {memory: null, message: "Done"}}}); await running;
});

test("a stale cancellation failure cannot overwrite a newer request", async () => {
  const api = new FakeApi(); api.settings = {...settings, apiKeySource: "settings"};
  api.conversations = [first]; api.loads.set(first.id, async () => savedConversation(first));
  const task = deferred<import("./types").TaskResult>(); api.runTask = () => task.promise;
  const cancel = deferred<void>(); api.cancelCompaction = () => cancel.promise;
  const store = new ChatStore(api); await store.initialize(); await store.selectConversation(first.id);
  store.setDraft("/compact"); const running = store.runTask(taskFixtures[0], {}); const cancelling = store.cancelCompaction();
  task.resolve({taskId: "conversation.compact", outcome: {kind: "compaction", result: {memory: null, message: "Done"}}}); await running;
  const ask = deferred<ConversationAskResult>(); api.asks.push(() => ask.promise);
  store.setDraft("next request"); const sending = store.send();
  cancel.reject(new Error("old cancellation failed")); await cancelling;
  expect(store.getState().errorMessage).toBeNull();
  ask.resolve(result(first, "done", false)); await sending;
});


test("response resets clear only the owning chat's partial answer", async () => {
  const api = new FakeApi();
  const one = deferred<ConversationAskResult>();
  const two = deferred<ConversationAskResult>();
  api.asks.push(() => one.promise, () => two.promise);
  const store = new ChatStore(api);
  await store.initialize();
  const owner = store.getState().activeSessionId;
  store.setDraft("first request"); const sendingOne = store.send();
  api.eventSinks[0]({event: "delta", data: {content: "Discard me"}});
  await store.newChat();
  store.setDraft("second request"); const sendingTwo = store.send();
  api.eventSinks[1]({event: "delta", data: {content: "Keep me"}});
  api.eventSinks[0]({event: "responseReset"});
  expect(store.getState().messages.at(-1)?.content).toBe("Keep me");
  await store.selectSession(owner);
  expect(store.getState().messages.at(-1)?.content).toBe("");
  expect(store.getState().status).toBe("streaming");
  expect(store.getState().errorMessage).toBeNull();
  api.eventSinks[0]({event: "delta", data: {content: "Recovered"}});
  expect(store.getState().messages.at(-1)?.content).toBe("Recovered");
  one.resolve(result(first, "Recovered", true)); await sendingOne;
  api.eventSinks[0]({event: "responseReset"});
  expect(store.getState().messages.at(-1)?.content).toBe("Recovered");
  two.resolve(result(second, "Keep me", true)); await sendingTwo;
});


test("progress updates belong to their running session and cannot alter a saved answer", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise);
  const store = new ChatStore(api); await store.initialize();
  const owner = store.getState().activeSessionId;
  store.setDraft("do work"); const sending = store.send();
  await store.newChat(); store.setDraft("keep my new draft");
  api.eventSinks[0]({event: "progressPreview", data: {message: "Inspecting"}});
  api.eventSinks[0]({event: "progress", data: {message: "Inspecting files"}});
  expect(store.getState().draftText).toBe("keep my new draft");
  expect(store.getState().messages).toHaveLength(0);
  await store.selectSession(owner);
  expect(store.getState().messages.at(-1)?.progressPreview).toBeUndefined();
  api.eventSinks[0]({event: "progressPreview", data: {message: "Next step"}});
  expect(store.getState().messages.at(-1)?.progressPreview).toBe("Next step");
  api.eventSinks[0]({event: "progressPreview", data: {message: null}});
  expect(store.getState().messages.at(-1)?.progressPreview).toBeUndefined();
  expect(store.getState().messages.at(-1)?.progressMessage).toBe("Inspecting files");
  api.eventSinks[0]({event: "responseReset"});
  expect(store.getState().messages.at(-1)?.progressMessage).toBe("Inspecting files");
  pending.resolve(result(first, "Done", true)); await sending;
  expect(store.getState().messages.at(-1)?.progressMessage).toBeUndefined();
  api.eventSinks[0]({event: "progress", data: {message: "stale update"}});
  expect(store.getState().messages.at(-1)?.content).toBe("Done");
  expect(store.getState().messages.at(-1)?.progressMessage).toBeUndefined();
});

test.each([false, true])("chat model changes rebase untouched retained Settings models (profiles: %s)", async profiles => {
  const api = new FakeApi();
  const profile = {provider:"deepseek" as const,name:"DeepSeek",envPrefix:"DEEPSEEK",apiKeySource:"settings" as const,source:{provider:"deepseek" as const,sourceId:"test-source"},
    baseUrl:settings.baseUrl,model:settings.model,activeModel:settings.activeModel,environmentOverrides:[],modelLimits:{},capabilities:{},allowKeyless:false,requestOutputTokens:4096};
  api.settings = {...settings,apiKeySource:"settings",...(profiles ? {provider:"deepseek" as const,providers:[profile]} : {})};
  api.setModel = async model => ({...api.settings,model,activeModel:model,...(profiles ? {providers:[{...profile,model,activeModel:model}]} : {})});
  const store = new ChatStore(api);await store.initialize();store.openSettings();
  store.updateSettingsDraft({apiKey:"unsaved-key"});store.backToChat();
  await store.selectModel("deepseek-v4-pro");store.openSettings();
  expect(store.getState().settingsDraft?.model).toBe("deepseek-v4-pro");
  expect(store.getState().settingsDraft?.apiKey).toBe("unsaved-key");
  await store.saveSettings({stayInSettings:true});
  expect(api.savedSettings.at(-1)?.model).toBe("deepseek-v4-pro");
  if (profiles) expect(api.savedSettings.at(-1)?.profilePatches?.[0].model).toBe("deepseek-v4-pro");
});

test("chat model changes preserve an explicitly edited Settings model", async () => {
  const api = new FakeApi();api.settings={...settings,apiKeySource:"settings"};
  const store=new ChatStore(api);await store.initialize();store.openSettings();
  store.updateSettingsDraft({model:"manual-choice"});store.backToChat();
  await store.selectModel("deepseek-v4-pro");store.openSettings();
  expect(store.getState().settingsDraft?.model).toBe("manual-choice");
});

test("empty draft process scopes are released on New chat without closing saved chats",async()=>{
 const api=new FakeApi();const released:import("./process-types").ProcessContext[]=[];let issued=0;
 api.openProcessScope=async context=>({scopeId:context.scopeId??`scope-${++issued}`});api.releaseProcessScope=async context=>{released.push(context);};
 const store=new ChatStore(api);await store.initialize();for(let index=0;index<70;index++)await store.newChat();
 expect(released).toHaveLength(70);expect(issued).toBe(71);expect(released.every(context=>context.conversationId===null)).toBe(true);
});

test("revisiting empty sessions releases their old scopes and same-owner selection is a no-op",async()=>{
 const api=new FakeApi();const active=new Set<string>();let issued=0;
 api.openProcessScope=async context=>{if(context.scopeId)return{scopeId:context.scopeId};if(active.size>=64)throw new Error("native scope capacity");const scopeId=`scope-${++issued}`;active.add(scopeId);return{scopeId};};
 api.releaseProcessScope=async context=>{active.delete(context.scopeId!);};
 const store=new ChatStore(api);await store.initialize();for(let i=0;i<70;i++)await store.newChat();
 for(let i=1;i<=70;i++)await store.selectSession(`local-${i}`);
 expect(active.size).toBe(1);const count=issued;await store.selectSession(store.getState().activeSessionId);expect(issued).toBe(count);
});

test("closing a failed draft releases its processes without deleting conversation history",async()=>{
 const api=new FakeApi();const released:import("./process-types").ProcessContext[]=[];const deleted:string[]=[];
 api.releaseProcessScope=async context=>{released.push(context);};api.deleteConversation=async id=>{deleted.push(id);};api.asks.push(async()=>{throw new Error("fake provider failure");});
 const store=new ChatStore(api);await store.initialize();store.setDraft("start service");await store.send();expect(store.getState().activeConversationId).toBeNull();
 const previous=store.getState().activeSessionId;await store.deleteActive();expect(released).toHaveLength(1);expect(deleted).toEqual([]);expect(store.getState().activeSessionId).not.toBe(previous);
});

test("waiting inputs drain in order while another chat is selected", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const firstTurn = deferred<ConversationAskResult>(); const nextTurn = deferred<ConversationAskResult>();
  api.asks.push(() => firstTurn.promise, () => nextTurn.promise);
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  const owner = store.getState().activeSessionId;
  store.setDraft("later"); await store.send();
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["later"]);
  expect(store.getState().draftText).toBe("");
  await store.newChat(); firstTurn.resolve(result(first, "first answer", true)); await running;
  expect(api.askCalls.map(call => call.prompt)).toEqual(["start", "later"]);
  expect(store.getState().messages).toEqual([]);
  nextTurn.resolve(result(first, "second answer", false)); await Promise.resolve();
  await store.selectSession(owner); expect(store.getState().messages.at(-1)?.content).toBe("second answer");
});

async function sendSupplement(store: ChatStore, content: string): Promise<void> {
  store.setDraft(content); await store.send();
  const queued = store.getState().queuedInputs?.at(-1);
  if (queued) await store.steerQueuedInput(queued.id);
}

test("supplement waits for request identity and preserves assistant delta routing", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const submissions: string[] = [];
  Object.assign(api, {submitTurnInput: async (_context: unknown, request: string, id: string, content: string) => {
    submissions.push(request + ":" + content); return {id, accepted: true, finished: false};
  }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  await sendSupplement(store, "correction");
  expect(submissions).toEqual([]);
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn-1"}});
  await Promise.resolve(); await Promise.resolve();
  expect(submissions).toEqual(["turn-1:correction"]);
  api.eventSinks[0]({event: "delta", data: {content: "answer"}});
  expect(store.getState().messages.find(message => message.role === "assistant")?.content).toBe("answer");
  expect(store.getState().messages.at(-1)?.content).toBe("correction");
  pending.resolve(result(first, "final answer", true)); await running;
  expect(store.getState().messages.find(message => message.role === "assistant")?.content).toBe("final answer");
});

test("Stop suppresses late deltas, retains partial and pauses queued followups", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  Object.assign(api, {stopChatRequest: async () => {}});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  api.eventSinks[0]({event: "delta", data: {content: "partial"}});
  store.setDraft("later"); await store.send(); await store.stopActiveRequest();
  api.eventSinks[0]({event: "delta", data: {content: "late"}});
  expect(store.getState().messages.at(-1)?.content).toBe("partial");
  expect(store.getState().stopping).toBe(true);
  pending.resolve({...result(first, "partial", true), interrupted: true}); await running;
  expect(store.getState().messages.at(-1)).toMatchObject({content: "partial", interrupted: true, delivery: "saved"});
  expect(store.getState().queuePaused).toBe(true);
  expect(store.getState().draftText).toBe(""); expect(api.askCalls).toHaveLength(1);
});

test("sealed steering input safely becomes a followup even if final result wins receipt race", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(), receipt = deferred<{id: string; accepted: boolean; finished: boolean}>();
  const followup = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise, () => followup.promise);
  Object.assign(api, {submitTurnInput: async () => receipt.promise});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "old"}});
  await sendSupplement(store, "late input"); await Promise.resolve();
  pending.resolve({...result(first, "answer", true), additionalInputs: []}); await running;
  expect(api.askCalls.map(call => call.prompt)).toEqual(["start", "late input"]);
  receipt.resolve({id: "ignored", accepted: false, finished: true}); await Promise.resolve(); await Promise.resolve();
  expect(store.getState().queuedInputs).toEqual([]);
  followup.resolve(result(first, "followup", false));
});

test("queue bounds retain draft and failed turns require explicit resume", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(), followup = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise, () => followup.promise);
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  for (let index = 0; index < 16; index++) { store.setDraft(`queued ${index}`); await store.send(); }
  store.setDraft("overflow"); await store.send();
  expect(store.getState().queuedInputs).toHaveLength(16); expect(store.getState().draftText).toBe("overflow");
  const removed = store.getState().queuedInputs![0].id; store.removeQueuedInput(removed);
  pending.reject(new Error("provider failed")); await running;
  expect(store.getState().queuePaused).toBe(true); expect(api.askCalls).toHaveLength(1);
  await store.resumeQueue(); expect(api.askCalls[1].prompt).toBe("queued 1");
  followup.resolve({...result(first, "done", true), interrupted: true});
});

test("waiting messages drain after a conversation task completes", async () => {
  const api = new FakeApi(); api.settings = {...settings, apiKeySource: "environment"}; api.conversations = [first]; api.loads.set(first.id, async () => savedConversation(first));
  const store = new ChatStore(api); await store.initialize(); await store.selectConversation(first.id);
  const taskDone = deferred<import("./types").TaskResult>();
  api.runTask = async () => taskDone.promise;
  const answer = deferred<ConversationAskResult>(); api.asks.push(() => answer.promise);
  const task = taskFixtures[0]; const running = store.runTask(task, {});
  store.setDraft("after task"); await store.send();
  taskDone.resolve({taskId: task.id, outcome: {kind: "compaction", result: {memory: null, message: "Done"}}});
  await running; expect(api.askCalls.map(call => call.prompt)).toEqual(["after task"]);
  answer.resolve(result(first, "done", false));
});

test("accepted steering receipt on a sealed turn never duplicates the input as a followup", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string) => ({id, accepted: true, finished: true})});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  await sendSupplement(store, "change"); await Promise.resolve(); await Promise.resolve();
  expect(store.getState().queuedInputs).toEqual([]);
  const id = store.getState().messages.at(-1)!.inputId!;
  pending.resolve({...result(first, "done", true), additionalInputs: [{id, content: "change", createdAt: first.updatedAt}]}); await running;
  expect(api.askCalls).toHaveLength(1);
  expect(store.getState().messages.find(message => message.inputId === id)?.inputStatus).toBe("received");
});

test("buffered supplements are bounded before a request identity arrives", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  Object.assign(api, {submitTurnInput: async () => { throw new Error("should stay buffered"); }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  for (let index = 0; index < 32; index++) { await sendSupplement(store, `supplement ${index}`); }
  await sendSupplement(store, "overflow");
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["overflow"]);
  expect(store.getState().messages.filter(message => message.inputId)).toHaveLength(32);
  await store.stopActiveRequest(); pending.resolve({...result(first, "", true), interrupted: true}); await running;
});

test("Stop captures the displayed UTF-8 prefix before delayed native acknowledgement", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(), stopped = deferred<void>(); api.asks.push(() => pending.promise);
  const snapshots: unknown[] = [];
  Object.assign(api, {stopChatRequest: async (_context: unknown, _id: string, snapshot: unknown) => { snapshots.push(snapshot); return stopped.promise; }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  api.eventSinks[0]({event: "delta", data: {content: "é🌍", responseEpoch: 7}});
  const stopping = store.stopActiveRequest();
  api.eventSinks[0]({event: "delta", data: {content: "hidden", responseEpoch: 7}});
  await Promise.resolve(); expect(snapshots).toEqual([{responseEpoch: 7, displayedBytes: 6}]);
  stopped.resolve(); await stopping;
  pending.resolve({...result(first, "é🌍", true), interrupted: true}); await running;
  expect(store.getState().messages.at(-1)?.content).toBe("é🌍");
});

test("Stop buffers the fallback reset epoch and visible prefix until RequestStarted", async () => {
  const api = new FakeApi(); const store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const snapshots: unknown[] = [];
  Object.assign(api, {stopChatRequest: async (_context: unknown, _id: string, snapshot: unknown) => { snapshots.push(snapshot); }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "delta", data: {content: "discarded"}});
  api.eventSinks[0]({event: "responseReset"});
  api.eventSinks[0]({event: "delta", data: {content: "你"}});
  await store.stopActiveRequest(); expect(snapshots).toEqual([]);
  api.eventSinks[0]({event: "responseReset"});
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  await Promise.resolve(); await Promise.resolve();
  expect(snapshots).toEqual([{responseEpoch: 1, displayedBytes: 3}]);
  pending.resolve({...result(first, "你", true), interrupted: true}); await running;
});

test("failed ask rescues an unresolved supplement into the paused queue", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(), receipt = deferred<{id: string; accepted: boolean; finished: boolean}>(); api.asks.push(() => pending.promise);
  Object.assign(api, {submitTurnInput: async () => receipt.promise});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  await sendSupplement(store, "rescue me"); await Promise.resolve();
  pending.reject(new Error("request failed")); await running;
  expect(store.getState().queuePaused).toBe(true);
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["rescue me"]);
  receipt.resolve({id: "old", accepted: false, finished: true}); await Promise.resolve();
  expect(store.getState().queuedInputs).toHaveLength(1);
});

test("accepted input acknowledgement reconciles a rejected receipt without a queued retry", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(), receipt = deferred<{id: string; accepted: boolean; finished: boolean}>(); api.asks.push(() => pending.promise);
  let inputId = "";
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string) => { inputId = id; return receipt.promise; }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  await sendSupplement(store, "applied once"); await Promise.resolve();
  receipt.reject(new Error("receipt transport failed")); await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
  const input = {id: inputId, content: "applied once", createdAt: first.updatedAt};
  api.eventSinks[0]({event: "userInputAccepted", data: {input}});
  expect(store.getState().queuedInputs).toEqual([]);
  expect(store.getState().messages.filter(message => message.inputId === input.id)).toHaveLength(1);
  pending.resolve({...result(first, "done", true), additionalInputs: [input]}); await running;
  expect(store.getState().messages.find(message => message.inputId === input.id)).toMatchObject({delivery: "saved", inputStatus: "received"});
});

test("authoritative result removes a retry queued after a receipt transport failure", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise); let inputId = "";
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string) => { inputId = id; throw new Error("receipt failed"); }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  await sendSupplement(store, "applied once"); await Promise.resolve(); await Promise.resolve();
  pending.resolve({...result(first, "done", true), additionalInputs: [{id: inputId, content: "applied once", createdAt: first.updatedAt}]}); await running;
  expect(store.getState().queuedInputs).toEqual([]);
  expect(store.getState().messages.filter(message => message.content === "applied once")).toHaveLength(1);
});

test("already received supplement is not retried when request and receipt later fail", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(), receipt = deferred<{id: string; accepted: boolean; finished: boolean}>(); api.asks.push(() => pending.promise);
  let inputId = "";
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string) => { inputId = id; return receipt.promise; }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  await sendSupplement(store, "already applied"); await Promise.resolve();
  api.eventSinks[0]({event: "userInputAccepted", data: {input: {id: inputId, content: "already applied", createdAt: first.updatedAt}}});
  receipt.reject(new Error("lost acknowledgement")); await Promise.resolve(); await Promise.resolve();
  pending.reject(new Error("request failed")); await running;
  expect(store.getState().queuedInputs).toEqual([]);
  expect(store.getState().messages.filter(message => message.inputId === inputId)).toHaveLength(1);
});

for (const interrupted of [false, true]) test(`completed supplemental input order matches saved history (stopped=${interrupted})`, async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string) => ({id, accepted: true, finished: false})});
  store.setDraft("original"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  await sendSupplement(store, "first correction");
  await sendSupplement(store, "second correction"); await Promise.resolve(); await Promise.resolve();
  const inputs = store.getState().messages.filter(message => message.inputId).map(message => ({id: message.inputId!, content: message.content, createdAt: first.updatedAt}));
  expect(store.getState().messages.map(message => message.role)).toEqual(["user", "assistant", "user", "user"]);
  pending.resolve({...result(first, interrupted ? "partial" : "answer", true), interrupted, additionalInputs: inputs}); await running;
  const expected = [{role: "user", content: "original"}, {role: "user", content: "first correction"}, {role: "user", content: "second correction"}, {role: "assistant", content: interrupted ? "partial" : "answer"}];
  expect(store.getState().messages.map(({role, content}) => ({role, content}))).toEqual(expected);
  api.loads.set(first.id, async () => ({metadata: first, messages: expected.map(message => ({...message, role: message.role as "user" | "assistant", createdAt: first.updatedAt}))}));
  const reloaded = new ChatStore(api); await reloaded.initialize(); await reloaded.selectConversation(first.id);
  expect(reloaded.getState().messages.map(({role, content}) => ({role, content}))).toEqual(expected);
});

test("new messages wait by default and Steer moves only the selected queued input", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const submissions: string[] = [];
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string, content: string) => {
    submissions.push(content); return {id, accepted: true, finished: false};
  }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  store.setDraft("later"); await store.send(); store.setDraft("change now"); await store.send();
  expect(submissions).toEqual([]);
  const selected = store.getState().queuedInputs![1];
  store.setDraft("unfinished draft"); await store.steerQueuedInput(selected.id); await Promise.resolve();
  expect(submissions).toEqual(["change now"]);
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["later"]);
  expect(store.getState().draftText).toBe("unfinished draft");
  store.setDraft("still waits"); await store.send();
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["later", "still waits"]);
  expect(submissions).toEqual(["change now"]);
  await store.stopActiveRequest();
  await store.steerQueuedInput(store.getState().queuedInputs![0].id);
  expect(store.getState().queuedInputs).toHaveLength(2);
  pending.resolve({...result(first, "", true), interrupted: true}); await running;
});

test("Send supplements immediately while waiting for tools and queues during inference", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const submitted: string[] = [];
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string, content: string) => {submitted.push(content); return {id, accepted: true, finished: false};}});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  api.eventSinks[0]({event: "modelState", data: {generating: false}});
  store.setDraft("adjust while waiting"); await store.send(); await Promise.resolve();
  expect(submitted).toEqual(["adjust while waiting"]); expect(store.getState().queuedInputs).toEqual([]);
  api.eventSinks[0]({event: "modelState", data: {generating: true}});
  store.setDraft("queued during inference"); await store.send();
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["queued during inference"]);
  await store.steerQueuedInput(store.getState().queuedInputs![0].id); await Promise.resolve(); await Promise.resolve();
  expect(submitted).toEqual(["adjust while waiting", "queued during inference"]);
  await store.stopActiveRequest(); pending.resolve({...result(first, "", true), interrupted: true}); await running;
});


test("native wire events unblock supplemental delivery and preserve Stop epoch", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const submitted: Array<{request: string; content: string}> = [];
  const snapshots: unknown[] = [];
  Object.assign(api, {
    submitTurnInput: async (_context: unknown, request: string, id: string, content: string) => {submitted.push({request, content}); return {id, accepted: true, finished: false};},
    stopChatRequest: async (_context: unknown, _request: string, snapshot: unknown) => {snapshots.push(snapshot);},
  });
  store.setDraft("find 50 news"); const running = store.send(); await Promise.resolve();
  store.setDraft("only 5 news"); await store.send();
  const queued = store.getState().queuedInputs![0]; await store.steerQueuedInput(queued.id);
  expect(submitted).toEqual([]);
  const events = nativeWireEvents as ChatEvent[];
  for (const event of events) api.eventSinks[0](event);
  await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
  expect(submitted).toEqual([{request: "wire-turn", content: "only 5 news"}]);
  await store.stopActiveRequest();
  expect(snapshots).toEqual([{responseEpoch: 7, displayedBytes: new TextEncoder().encode("Đang tìm…").byteLength}]);
  pending.resolve({...result(first, "Đang tìm…", true), interrupted: true}); await running;
});

test("accepted steering renders its next answer below the instruction before turn completion", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string) => ({id, accepted: true, finished: false})});
  store.setDraft("find 50 news"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  api.eventSinks[0]({event: "delta", data: {content: "old decision"}});
  await sendSupplement(store, "actually only 5 news");
  const input = {id: store.getState().messages.at(-1)!.inputId!, content: "actually only 5 news", createdAt: first.updatedAt};
  api.eventSinks[0]({event: "userInputAccepted", data: {input}});
  api.eventSinks[0]({event: "responseReset"});
  api.eventSinks[0]({event: "delta", data: {content: "new decision for 5 news"}});
  expect(store.getState().messages.map(({role, content}) => ({role, content}))).toEqual([
    {role: "user", content: "find 50 news"}, {role: "user", content: "actually only 5 news"}, {role: "assistant", content: "new decision for 5 news"},
  ]);
  api.eventSinks[0]({event: "userInputAccepted", data: {input}});
  expect(store.getState().messages.at(-1)?.content).toBe("new decision for 5 news");
  pending.resolve({...result(first, "new decision for 5 news", true), additionalInputs: [input]}); await running;
  expect(store.getState().messages.filter(message => message.inputId === input.id)).toHaveLength(1);
  expect(store.getState().messages.at(-1)?.content).toBe("new decision for 5 news");
});

test("accepted inputs still count toward the supplement limit after reply relocation", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  let submissions = 0;
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string, content: string) => {
    submissions++;
    api.eventSinks[0]({event: "userInputAccepted", data: {input: {id, content, createdAt: first.updatedAt}}});
    return {id, accepted: true, finished: false};
  }});
  store.setDraft("start"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  for (let index = 0; index < 32; index++) {
    await sendSupplement(store, `instruction ${index}`); await Promise.resolve(); await Promise.resolve();
  }
  await sendSupplement(store, "overflow"); await Promise.resolve(); await Promise.resolve();
  expect(submissions).toBe(32);
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["overflow"]);
  const inputs = store.getState().messages.filter(message => message.inputId && message.inputStatus === "received").map(message => ({id: message.inputId!, content: message.content, createdAt: first.updatedAt}));
  await store.stopActiveRequest(); pending.resolve({...result(first, "", true), interrupted: true, additionalInputs: inputs}); await running;
});

test("queued input enters the active turn at the next idle model boundary", async () => {
  const api = new FakeApi(), store = new ChatStore(api); await store.initialize();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const submitted: string[] = [];
  Object.assign(api, {submitTurnInput: async (_context: unknown, _request: string, id: string, content: string) => {submitted.push(content); return {id, accepted: true, finished: false};}});
  store.setDraft("find 50 news"); const running = store.send(); await Promise.resolve();
  api.eventSinks[0]({event: "requestStarted", data: {requestId: "turn"}});
  api.eventSinks[0]({event: "modelState", data: {generating: true}});
  store.setDraft("actually 5 news"); await store.send(); expect(submitted).toEqual([]);
  api.eventSinks[0]({event: "modelState", data: {generating: false}});
  await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
  expect(submitted).toEqual(["actually 5 news"]); expect(api.askCalls).toHaveLength(1);
  expect(store.getState().queuedInputs).toEqual([]);
  api.eventSinks[0]({event: "modelState", data: {generating: true}});
  store.setDraft("keep paused"); await store.send();
  await store.stopActiveRequest();
  api.eventSinks[0]({event: "modelState", data: {generating: false}});
  await Promise.resolve(); await Promise.resolve();
  expect(submitted).toEqual(["actually 5 news"]);
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["keep paused"]);
  pending.resolve({...result(first, "", true), interrupted: true}); await running;
});

test("agent commands stay queued instead of steering the current Atlas turn", async () => {
  const api = new FakeApi();
  (api as AtlasApi).submitTurnInput = async (_context, _request, id) => ({id, accepted: true, finished: false});
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const store = new ChatStore(api); await store.initialize();
  store.setDraft("original work"); const sending = store.send();
  api.eventSinks[0]({event: "modelState", data: {generating: false}});
  store.setDraft("/reviewer inspect this"); await store.send();
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["/reviewer inspect this"]);
  expect(store.getState().messages.filter(message => message.inputId)).toHaveLength(0);
  api.eventSinks[0]({event: "modelState", data: {generating: false}});
  expect(store.getState().queuedInputs).toHaveLength(1);
  // Keep the queued command paused while the first turn ends.
  pending.resolve({...result(first, "done", true), interrupted: true}); await sending;
});


test("agent catalog discards a response from a previous chat context", async () => {
  const api = new FakeApi();
  const old = deferred<import("./agent-types").AgentCommand[]>();
  let firstCatalog = true;
  (api as AtlasApi).listAgentCommands = async () => {
    if (firstCatalog) { firstCatalog = false; return old.promise; }
    return [{id: "project:builder", command: "builder", title: "Builder", description: "Current project", agentId: "project:builder", unavailableReason: null}];
  };
  const store = new ChatStore(api); await store.initialize();
  await store.newChat();
  old.resolve([{id: "project:foreign", command: "foreign", title: "Foreign", description: "Old project", agentId: "project:foreign", unavailableReason: null}]);
  await Promise.resolve(); await Promise.resolve();
  expect(store.getState().agentCommands?.map(agent => agent.command)).toEqual(["builder"]);
});

test("direct agent turns queue follow-up text even when a model-idle event arrives", async () => {
  const api = new FakeApi();
  (api as AtlasApi).submitTurnInput = async (_context, _request, id) => ({id, accepted: true, finished: false});
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const store = new ChatStore(api); await store.initialize();
  store.setDraft("/reviewer inspect this"); const sending = store.send();
  expect(store.getState().directAgent).toBe("reviewer");
  api.eventSinks[0]({event: "modelState", data: {generating: false}});
  store.setDraft("ordinary next request"); await store.send();
  expect(store.getState().queuedInputs?.map(input => input.content)).toEqual(["ordinary next request"]);
  expect(store.getState().messages.filter(message => message.inputId)).toHaveLength(0);
  pending.resolve({...result(first, "Reviewed", true), interrupted: true}); await sending;
  expect(store.getState().directAgent).toBeNull();
});

test("a direct agent finishes in its owning chat after navigation and normal input returns to Atlas", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>();
  api.asks.push(() => pending.promise, async () => result(first, "Atlas response", false));
  const store = new ChatStore(api); await store.initialize();
  const owner = store.getState().activeSessionId;
  store.setDraft("/reviewer inspect this"); const sending = store.send();
  await store.newChat(); store.setDraft("keep the new chat draft");
  pending.resolve(result(first, "personal:reviewer · Done\nChecked", true)); await sending;
  expect(store.getState().messages).toHaveLength(0);
  expect(store.getState().draftText).toBe("keep the new chat draft");
  await store.selectSession(owner);
  expect(store.getState().activeConversationId).toBe(first.id);
  expect(store.getState().messages.at(-1)?.content).toContain("personal:reviewer");
  expect(store.getState().directAgent).toBeNull();
  store.setDraft("ordinary follow-up"); await store.send();
  expect(api.askCalls.at(-1)?.prompt).toBe("ordinary follow-up");
  expect(store.getState().messages.at(-1)?.content).toBe("Atlas response");
});

test("journal warnings preserve committed conversation identity and successful delivery", async () => {
  const api = new FakeApi();
  api.asks.push(async () => ({ ...result(first, "saved answer", true), persistenceWarning: "Conversation saved; journal incomplete" }));
  const store = new ChatStore(api);
  await store.initialize();
  store.setDraft("task");
  await store.send();
  expect(store.getState().activeConversationId).toBe(first.id);
  expect(store.getState().status).toBe("idle");
  expect(store.getState().errorMessage).toBe("Conversation saved; journal incomplete");
  expect(store.getState().messages.at(-1)?.content).toBe("saved answer");
});

test("saved interrupted work retains its conversation identity and pauses the queue", async () => {
  const api = new FakeApi();
  const pending = deferred<ConversationAskResult>(); api.asks.push(() => pending.promise);
  const store = new ChatStore(api); await store.initialize();
  store.setDraft("do work"); const sending = store.send();
  store.setDraft("next request"); await store.send();
  pending.resolve({...result(first, "", true), failure: "Connection failed after five retries"});
  await sending;
  expect(store.getState().activeConversationId).toBe(first.id);
  expect(store.getState().messages[0].delivery).toBe("saved");
  expect(store.getState().messages.at(-1)?.failureReason).toContain("five retries");
  expect(store.getState().queuePaused).toBe(true);
  expect(store.getState().status).toBe("error");
  expect(api.askCalls).toHaveLength(1);
  store.setDraft("continue");
  await store.send();
  expect(api.askCalls[1].conversationId).toBe(first.id);
});

test("event compaction inspection stays with its owning chat and ignores stale refreshes", async()=>{
 const api=new FakeApi();api.conversations=[first,second];api.loads.set(first.id,async()=>savedConversation(first));api.loads.set(second.id,async()=>savedConversation(second));
 const pending=deferred<import("./types").EventCompactionView>();
 const view={checkpointId:"checkpoint-first",roots:[],warnings:[],inputBefore:8000,inputAfter:3000,targetReached:true};
 (api as AtlasApi).loadCompaction=async(id)=>id===first.id?pending.promise:{...view,checkpointId:"checkpoint-second"};
 const store=new ChatStore(api);await store.initialize();
 await store.selectConversation(first.id);store.setDraft("first draft");
 await store.selectConversation(second.id);await Promise.resolve();
 pending.resolve(view);await Promise.resolve();await Promise.resolve();
 expect(store.getState().eventCompaction?.checkpointId).toBe("checkpoint-second");expect(store.getState().draftText).not.toBe("first draft");
 await store.selectConversation(first.id);await Promise.resolve();expect(store.getState().eventCompaction?.checkpointId).toBe("checkpoint-first");expect(store.getState().draftText).toBe("first draft");
});
