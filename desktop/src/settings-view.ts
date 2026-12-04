import { compactionControls, compactionSettingsScope } from "./settings-compaction";
import { settingsModelLimits } from "./settings-model-limits";
import { DEFAULT_PROCESS_LIMITS, MAX_COMMANDS_PER_CHAT, MAX_COMMANDS_TOTAL } from "./process-limits";
import type { ChatStore } from "./chat-state";
import type { ChatState, CompactionPolicy, SettingsSection } from "./types";
import { createMcpSettingsPanel, type McpSettingsPanel } from "./mcp-settings";
import { createSkillsSettingsPanel, type SkillsSettingsPanel } from "./skills-settings";

const mcpPanels = new WeakMap<ChatStore, McpSettingsPanel>();
const skillsPanels = new WeakMap<ChatStore, SkillsSettingsPanel>();

export const settingsSections: Record<SettingsSection, { title: string; subtitle: string }> = {
  models: { title: "Models & providers", subtitle: "Choose how Atlas connects to your models." },
  compaction: { title: "Compaction", subtitle: "Set when Atlas compacts conversations and how much context it keeps." },
  connections: { title: "MCP connections", subtitle: "Manage the tools and services Atlas can connect to." },
  skills: { title: "Skills", subtitle: "Install and manage instructions Atlas can load for a task." },
  workspace: { title: "Workspace", subtitle: "Choose where new chats start working." },
  permissions: { title: "Permissions", subtitle: "Control tool approvals and simultaneous commands." },
};

/** Switch pages without replacing input nodes or the asynchronous connections panel. */
export function updateSettingsSection(container: HTMLElement, section: SettingsSection): void {
  for (const panel of container.querySelectorAll<HTMLElement>("[data-settings-section]")) {
    panel.hidden = panel.dataset.settingsSection !== section;
  }
  const title = container.querySelector<HTMLElement>("#settings-title");
  const subtitle = container.querySelector<HTMLElement>("[data-settings-subtitle]");
  if (title) title.textContent = settingsSections[section].title;
  if (subtitle) subtitle.textContent = settingsSections[section].subtitle;
  const footer = container.querySelector<HTMLElement>(".settings-actions");
  if (footer) footer.hidden = section === "connections" || section === "skills";
}

/** Refresh lightweight chrome while typed inputs and connection workers keep their identity. */
export function updateSettingsChrome(container: HTMLElement, state: Readonly<ChatState>, store: ChatStore): void {
  updateSettingsSection(container, state.settingsSection);
  updateModelLimitInputs(container, state);
  updateModelDiscovery(container, state);
  updateCompactionInputs(container, state);
  mcpPanels.get(store)?.updateContext(store.mcpContext(), state.activeSessionId);
  skillsPanels.get(store)?.updateContext(store.skillContext(), state.activeSessionId, state.settingsSection === "skills");
  const saving = state.settingsStatus === "saving";
  const changed = store.hasSettingsChanges();
  const save = container.querySelector<HTMLButtonElement>('.settings-actions [type="submit"]');
  if (save) {
    save.disabled = saving || !changed;
    save.textContent = saving ? "Saving…" : "Save changes";
  }
  for (const input of container.querySelectorAll<HTMLInputElement>("[data-settings-command-limit]")) {
    input.disabled = saving;
  }
  const discard = container.querySelector<HTMLButtonElement>("[data-discard-settings]");
  if (discard) discard.disabled = saving;
  const status = container.querySelector<HTMLElement>(".settings-draft-status");
  if (status) status.textContent = changed ? "Unsaved changes" : "No unsaved changes";
}

function updateModelLimitInputs(container: HTMLElement, state: Readonly<ChatState>): void {
  const {model, reported, override} = settingsModelLimits(state);
  for (const input of container.querySelectorAll<HTMLInputElement>("[data-settings-model-limit]")) {
    const key = input.dataset.settingsModelLimit as "contextWindow" | "maxOutputTokens";
    const value = override ? override[key] : reported[key];
    if (document.activeElement !== input) input.value = value ? String(value) : "";
    input.placeholder = "Unknown";
    input.disabled = state.settingsStatus === "saving" || !model;
    const hint = input.parentElement?.querySelector<HTMLElement>(".settings-hint");
    if (hint) hint.textContent = override
      ? "Custom capacity overrides for this model and endpoint. Set both values, or clear both to use reported limits."
      : reported[key]
        ? "Reported by the model provider. Edit to override for this model and endpoint."
        : "Not reported for this model. Refresh models or enter both capacity overrides.";
  }
}

function updateModelDiscovery(container: HTMLElement, state: Readonly<ChatState>): void {
  const host = container.querySelector<HTMLElement>("[data-settings-model-catalog]");
  const draft = state.settingsDraft;
  if (!host || !draft) return;
  const saving = state.settingsStatus === "saving";
  const refresh = host.querySelector<HTMLButtonElement>("[data-refresh-settings-models]")!;
  refresh.textContent = state.settingsModelsStatus === "loading" ? "Loading models…" : "Refresh models";
  refresh.disabled = saving || state.settingsModelsStatus === "loading";
  const select = host.querySelector<HTMLSelectElement>("[data-settings-model-list]")!;
  const models = state.settingsModels ?? [];
  const choices = JSON.stringify(models.map(model => [model.id, model.name]));
  if (host.dataset.modelChoices !== choices) {
    host.dataset.modelChoices = choices;
    const placeholder = document.createElement("option"); placeholder.value = ""; placeholder.textContent = "Choose a model";
    select.replaceChildren(placeholder);
    for (const model of models) {
      const option = document.createElement("option"); option.value = model.id; option.textContent = model.name; select.append(option);
    }
  }
  select.hidden = !models.length;
  select.value = draft.model;
  const profile = state.settings?.providers?.find(item => item.provider === draft.selectedProvider);
  select.disabled = saving || !!profile?.environmentOverrides.includes("model");
  const error = host.querySelector<HTMLElement>("[data-settings-model-error]")!;
  error.textContent = state.settingsModelsError ?? "";
  error.hidden = !state.settingsModelsError;
}

function settingsCard(title: string, description?: string): HTMLElement {
  const card = document.createElement("div");
  card.className = "settings-card";
  const heading = document.createElement("h2");
  heading.textContent = title;
  card.append(heading);
  if (description) {
    const hint = document.createElement("p");
    hint.className = "settings-hint";
    hint.textContent = description;
    card.append(hint);
  }
  return card;
}


function field(
  labelText: string,
  input: HTMLInputElement | HTMLSelectElement,
  hint?: string,
): HTMLLabelElement {
  input.dataset.settingsField = labelText;
  const label = document.createElement("label");
  label.className = "settings-field";
  const title = document.createElement("span");
  title.className = "settings-label";
  title.textContent = labelText;
  label.append(title, input);
  if (hint) {
    const help = document.createElement("span");
    help.className = "settings-hint";
    help.textContent = hint;
    label.append(help);
  }
  return label;
}

function inputFor(
  value: string,
  onInput: (value: string) => void,
  disabled = false,
): HTMLInputElement {
  const input = document.createElement("input");
  input.value = value;
  input.disabled = disabled;
  input.addEventListener("input", () => onInput(input.value));
  return input;
}

function updateCompactionInputs(container: HTMLElement, state: Readonly<ChatState>): void {
  const panel = container.querySelector<HTMLElement>('[data-settings-section="compaction"]');
  if (!panel) return;
  const select = panel.querySelector<HTMLSelectElement>("[data-compaction-scope]")!;
  const scope = compactionSettingsScope(state);
  const policy = scope?.override ?? scope?.inherited;
  const saving = state.settingsStatus === "saving";
  select.value = state.compactionScope;
  select.disabled = saving || !state.settings?.compactionDefaults;
  const controls = panel.querySelector<HTMLFieldSetElement>("[data-compaction-controls]")!;
  controls.hidden = !policy;
  controls.disabled = saving || !policy;
  const hint = panel.querySelector<HTMLElement>("[data-compaction-description]")!;
  hint.textContent = !state.settings?.compactionDefaults
    ? "Compaction settings are unavailable."
    : !scope ? "Select a model and save its connection in Models & providers to edit a model policy."
    : scope.kind === "model"
      ? `Policy for ${scope.model} on the selected endpoint.`
      : "The global policy applies to all models without a model policy.";
  const reset = panel.querySelector<HTMLButtonElement>("[data-compaction-reset]")!;
  reset.disabled = saving || !scope?.override;
  reset.textContent = scope?.kind === "model" ? "Clear model policy" : "Reset to agent defaults";
  if (!policy) return;
  panel.querySelector<HTMLInputElement>('[data-compaction-field="auto_enabled"]')!.checked = policy.auto_enabled;
  panel.querySelector<HTMLInputElement>('[data-compaction-field="mask_thinking_on_compact"]')!.checked = policy.mask_thinking_on_compact;
  for (const [key] of compactionControls) {
    const input = panel.querySelector<HTMLInputElement>(`[data-compaction-field="${key}"]`)!;
    const value = Number.isFinite(policy[key]) ? String(policy[key]) : "";
    if (input.value !== value && !(input === document.activeElement && input.valueAsNumber === policy[key])) {
      input.value = value;
    }
  }
}

function compactionSection(store: ChatStore): HTMLElement {
  const panel = document.createElement("section");
  panel.dataset.settingsSection = "compaction";
  panel.className = "settings-category-page";
  const card = settingsCard("Compaction policy");
  const select = document.createElement("select");
  select.dataset.compactionScope = "";
  for (const [value, text] of [["global", "Global"], ["model", "Selected model"]]) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = text;
    select.append(option);
  }
  select.addEventListener("change", () => store.selectCompactionScope(select.value === "model" ? "model" : "global"));
  const hint = document.createElement("p");
  hint.className = "settings-hint";
  hint.dataset.compactionDescription = "";
  const controls = document.createElement("fieldset");
  controls.dataset.compactionControls = "";
  controls.className = "settings-compaction-controls";
  const legend = document.createElement("legend");
  legend.textContent = "Policy controls";
  controls.append(legend);
  const update = (patch: Partial<CompactionPolicy>) => {
    const scope = compactionSettingsScope(store.getState());
    if (scope) store.updateCompactionPolicy({...(scope.override ?? scope.inherited), ...patch});
  };
  const checkbox = document.createElement("input");
  checkbox.type = "checkbox";
  checkbox.dataset.compactionField = "auto_enabled";
  checkbox.dataset.settingsField = "Enable automatic compaction";
  checkbox.addEventListener("change", () => update({auto_enabled: checkbox.checked}));
  const auto = document.createElement("label");
  auto.className = "settings-check";
  auto.append(checkbox, "Enable automatic compaction");
  controls.append(auto);
  const mask = document.createElement("input");
  mask.type = "checkbox";
  mask.dataset.compactionField = "mask_thinking_on_compact";
  mask.dataset.settingsField = "Mask older thinking during compaction";
  mask.addEventListener("change", () => update({mask_thinking_on_compact: mask.checked}));
  const masking = document.createElement("label");
  masking.className = "settings-check";
  masking.append(mask, "Mask older thinking during compaction");
  controls.append(masking);
  for (const [key, label, min, max] of compactionControls) {
    const input = document.createElement("input");
    input.type = "number";
    input.min = String(min);
    input.max = String(max);
    input.step = "1";
    input.dataset.compactionField = key;
    input.addEventListener("input", () => update({[key]: input.valueAsNumber}));
    controls.append(field(label, input, max === Number.MAX_SAFE_INTEGER ? undefined : `${min}–${max}`));
  }
  const reset = document.createElement("button");
  reset.type = "button";
  reset.className = "secondary-button";
  reset.dataset.compactionReset = "";
  reset.addEventListener("click", () => store.updateCompactionPolicy(null));
  card.append(field("Policy scope", select), hint, controls, reset);
  panel.append(card);
  return panel;
}

export function renderSettings(
  container: HTMLElement,
  state: Readonly<ChatState>,
  store: ChatStore,
): void {
  container.replaceChildren();
  const draft = state.settingsDraft;
  const settings = state.settings;
  if (!draft || !settings) return;

  const panel = document.createElement("section");
  panel.className = "settings-panel";
  panel.setAttribute("aria-labelledby", "settings-title");
  const heading = document.createElement("div");
  heading.className = "settings-heading";
  const title = document.createElement("h1");
  title.id = "settings-title";
  title.textContent = "Settings";
  const subtitle = document.createElement("p");
  subtitle.dataset.settingsSubtitle = "";
  heading.append(title, subtitle);

  const form = document.createElement("form");
  form.className = "settings-form";
  form.dataset.settingsForm = "";
  const modelSection = document.createElement("section");
  modelSection.dataset.settingsSection = "models";
  modelSection.className = "settings-category-page";
  const connectionCard = settingsCard("Model connection", "Credentials and endpoint for the selected provider.");
  const limitsCard = settingsCard("Model limits & memory", "Optional capacity overrides apply to this model and endpoint.");
  const workspaceSection = document.createElement("section");
  workspaceSection.dataset.settingsSection = "workspace";
  workspaceSection.className = "settings-category-page";
  const permissionsSection = document.createElement("section");
  permissionsSection.dataset.settingsSection = "permissions";
  permissionsSection.className = "settings-category-page";
  const connectionsSection = document.createElement("section");
  connectionsSection.dataset.settingsSection = "connections";
  connectionsSection.className = "settings-category-page";
  const skillsSection = document.createElement("section");
  skillsSection.dataset.settingsSection = "skills";
  skillsSection.className = "settings-category-page";
  const saving = state.settingsStatus === "saving";
  const profile = settings.providers?.find(p => p.provider === draft.selectedProvider);
  const overridden = new Set(profile?.environmentOverrides ?? settings.environmentOverrides);
  const credentialSource = profile?.apiKeySource ?? settings.apiKeySource;
  const envPrefix = profile?.envPrefix ?? "DEEPSEEK";
  const limitModel = settingsModelLimits(state).model;
  if (settings.providers) {
    const label = document.createElement("label"); label.className = "settings-field";
    const title = document.createElement("span"); title.className = "settings-label"; title.textContent = "Provider";
    const select = document.createElement("select"); select.dataset.settingsProvider = "";
    select.setAttribute("aria-label", "Provider");
    select.disabled = saving || settings.environmentOverrides.includes("provider");
    for (const item of settings.providers) { const option = document.createElement("option"); option.value = item.provider; option.textContent = item.name; select.append(option); }
    select.value = draft.selectedProvider ?? settings.provider ?? "";
    select.addEventListener("change", () => store.selectSettingsProvider(select.value as import("./types").ProviderId));
    label.append(title, select);
    if (settings.environmentOverrides.includes("provider")) { const hint = document.createElement("span"); hint.className = "settings-hint"; hint.textContent = "Controlled by ATLAS_PROVIDER."; label.append(hint); }
    connectionCard.append(label);
  }

  const key = inputFor(
    draft.apiKey,
    (apiKey) => store.updateSettingsDraft({ apiKey, clearApiKey: false }),
    saving || overridden.has("apiKey"),
  );
  key.type = "password";
  key.autocomplete = "new-password";
  key.placeholder = credentialSource === "missing" ? "Enter API key" : "Leave blank to keep current key";
  key.dataset.settingsApiKey = "";
  const keySource =
    credentialSource === "environment"
      ? "The API key is currently supplied by the environment and is never copied into Settings."
      : credentialSource === "settings"
        ? "A key is saved locally. Leave this blank to keep it."
        : "No API key is configured.";
  connectionCard.append(field(`${profile?.name ?? "DeepSeek"} API key`, key, keySource));

  const clearRow = document.createElement("label");
  clearRow.className = "settings-check";
  const clear = document.createElement("input");
  clear.type = "checkbox";
  clear.checked = draft.clearApiKey;
  clear.disabled = saving || credentialSource === "environment";
  clear.addEventListener("change", () =>
    store.updateSettingsDraft({ clearApiKey: clear.checked, apiKey: "" }),
  );
  const clearText = document.createElement("span");
  clearText.textContent = "Remove the locally saved API key";
  clearRow.append(clear, clearText);
  connectionCard.append(clearRow);

  const baseUrl = inputFor(
    draft.baseUrl,
    (value) => store.updateSettingsDraft({ baseUrl: value }),
    saving || overridden.has("baseUrl"),
  );
  connectionCard.append(
    field(
      "Base URL",
      baseUrl,
      overridden.has("baseUrl") ? `Controlled by ${envPrefix}_BASE_URL.` : undefined,
    ),
  );

  if (profile) {
    const model = inputFor(draft.model, value => store.updateSettingsDraft({model: value}), saving || overridden.has("model"));
    model.dataset.settingsModel = "";
    model.placeholder = "Enter model ID or choose below";
    connectionCard.append(field("Model", model, overridden.has("model") ? `Controlled by ${envPrefix}_MODEL.` : "Enter an exact model ID, or refresh the available models."));
    const catalog = document.createElement("div"); catalog.dataset.settingsModelCatalog = "";
    const refresh = document.createElement("button"); refresh.type = "button"; refresh.className = "secondary-button"; refresh.dataset.refreshSettingsModels = "";
    refresh.addEventListener("click", () => void store.refreshSettingsModels());
    const select = document.createElement("select"); select.setAttribute("aria-label", "Available models"); select.dataset.settingsModelList = "";
    select.addEventListener("change", () => { if (select.value) store.updateSettingsDraft({model: select.value}); });
    const error = document.createElement("p"); error.className = "settings-error"; error.setAttribute("role", "alert"); error.dataset.settingsModelError = "";
    catalog.append(refresh, select, error); connectionCard.append(catalog);
    const advanced = document.createElement("details"); advanced.className = "settings-advanced";
    const summary = document.createElement("summary"); summary.textContent = "Advanced model options"; advanced.append(summary);
    for (const [name,labelText] of [["temperature","Temperature parameter"],["topP","Top-p parameter"],["jsonMode","JSON response mode"],["streamUsage","Request streamed usage"],["imageInput","Image input"]] as const) {
      if ((name === "streamUsage" && profile.provider !== "openai-compatible") || (name === "jsonMode" && profile.provider === "anthropic")) continue;
      const label = document.createElement("label"); label.className = "settings-field";
      const title = document.createElement("span"); title.textContent = labelText;
      const select = document.createElement("select"); select.setAttribute("aria-label",labelText); select.disabled = saving;
      for (const [value,text] of [["","Provider default"],["true","Enabled"],["false","Disabled"]]) { const option = document.createElement("option"); option.value = value; option.textContent = text; select.append(option); }
      const value = draft.capabilities?.[name]; select.value = value == null ? "" : String(value);
      select.addEventListener("change", () => store.updateSettingsDraft({capabilities: {...store.getState().settingsDraft?.capabilities,[name]:select.value === "" ? null : select.value === "true"}}));
      label.append(title,select); advanced.append(label);
    }
    const output = inputFor(String(draft.requestOutputTokens ?? profile.requestOutputTokens),value => store.updateSettingsDraft({requestOutputTokens: Number(value)}),saving);
    output.type = "number"; output.min = "1"; output.step = "1";
    advanced.append(field("Default output budget (tokens)",output,"Used when the request has no explicit output budget. This does not set model capacity."));
    if (profile.provider === "openai-compatible") {
      const label = document.createElement("label"); label.className = "settings-check";
      const toggle = document.createElement("input"); toggle.type = "checkbox"; toggle.checked = draft.allowKeyless ?? false; toggle.disabled = saving;
      toggle.addEventListener("change", () => store.updateSettingsDraft({allowKeyless: toggle.checked}));
      label.append(toggle, document.createTextNode("This endpoint does not require an API key")); advanced.append(label);
    }
    connectionCard.append(advanced);
  } else {
  const modelSummary = document.createElement("div");
  modelSummary.className = "settings-model-summary";
  const modelLabel = document.createElement("span");
  modelLabel.className = "settings-label";
  modelLabel.textContent = "Active model";
  const modelValue = document.createElement("strong");
  modelValue.textContent = settings.activeModel;
  const modelHint = document.createElement("span");
  modelHint.className = "settings-hint";
  modelHint.textContent = overridden.has("model")
    ? "Controlled by DEEPSEEK_MODEL. Remove that environment setting to choose a model in chat."
    : "Choose the active model from the chat composer after saving settings.";
  modelSummary.append(modelLabel, modelValue, modelHint);
  connectionCard.append(modelSummary);

  }

  const permissionGroup = document.createElement("fieldset");
  permissionGroup.className = "settings-permission-group";
  const legend = document.createElement("legend");
  legend.textContent = "Default tool access for new chats";
  permissionGroup.append(legend);
  for (const [value, labelText, description] of [
    ["ask", "Ask", "Read workspace files freely. Ask before changes, commands, external tools, or desktop access."],
    ["workspace", "Workspace", "Also allow non-destructive workspace changes. Ask before commands, deletion, external tools, or desktop access."],
    ["fullAccess", "Full access", "Atlas can run tools without asking. Your OS account permissions still apply."],
  ] as const) {
    const label = document.createElement("label");
    label.className = "settings-permission-card";
    const radio = document.createElement("input");
    radio.type = "radio";
    radio.name = "default-permission-mode";
    radio.value = value;
    radio.dataset.settingsPermissionMode = "";
    radio.checked = draft.defaultPermissionMode === value;
    radio.disabled = saving;
    radio.addEventListener("change", () => {
      if (radio.checked) store.updateSettingsDraft({ defaultPermissionMode: value });
    });
    const text = document.createElement("span");
    const title = document.createElement("strong"); title.textContent = labelText;
    const hint = document.createElement("span"); hint.className = "settings-hint"; hint.textContent = description;
    text.append(title, hint); label.append(radio, text); permissionGroup.append(label);
  }
  const permissionHint = document.createElement("p");
  permissionHint.className = "settings-hint";
  permissionHint.textContent = "This default applies to new chats. Each saved chat keeps its own selection.";
  permissionsSection.append(permissionGroup, permissionHint);
  const commandLimits = settingsCard("Concurrent commands", "Set how many commands Atlas can run at the same time, including background commands.");
  for (const [key, title, maximum] of [
    ["perChat", "Maximum commands per chat", MAX_COMMANDS_PER_CHAT],
    ["total", "Maximum commands across the app", MAX_COMMANDS_TOTAL],
  ] as const) {
    const input = document.createElement("input");
    input.type = "number"; input.min = "1"; input.max = String(maximum); input.step = "1"; input.required = true;
    input.value = String((draft.processLimits ?? DEFAULT_PROCESS_LIMITS)[key]);
    input.disabled = saving;
    input.dataset.settingsCommandLimit = key;
    input.dataset.settingsField = `commands-${key}`;
    input.addEventListener("input", () => {
      const limits = store.getState().settingsDraft?.processLimits ?? DEFAULT_PROCESS_LIMITS;
      store.updateSettingsDraft({processLimits: {...limits, [key]: input.valueAsNumber}});
    });
    commandLimits.append(field(title, input, `Choose a whole number from 1 to ${maximum}.`));
  }
  const limitHint = document.createElement("p");
  limitHint.className = "settings-hint";
  limitHint.textContent = "Saved limits apply to new command starts in all chats. Lowering a limit lets running commands finish. These counts do not limit CPU, memory, or child processes.";
  commandLimits.append(limitHint);
  permissionsSection.append(commandLimits);


  if (overridden.has("historyLimit")) {
    const history = inputFor(String(draft.historyLimit), () => {}, true);
    limitsCard.append(field("Conversation history messages", history, "Legacy history mode: controlled by ATLAS_HISTORY_MESSAGES. Automatic memory is disabled."));
  } else {
    const memoryHint = document.createElement("p");
    memoryHint.className = "settings-hint";
    memoryHint.textContent = "Choose /compact from the task menu to compact manually. Set automatic triggers and budgets in Compaction.";
    limitsCard.append(memoryHint);
  }
  const setLimit = (key: "contextWindow" | "maxOutputTokens", value: string) => {
    const {model, reported} = settingsModelLimits(store.getState());
    if (!model) return;
    const next = { ...(store.getState().settingsDraft?.modelLimits ?? {}) };
    const current = next[model] ?? { contextWindow: reported.contextWindow ?? 0, maxOutputTokens: reported.maxOutputTokens ?? 0 };
    next[model] = { ...current, [key]: value.trim() ? Number(value) : 0 };
    if (!next[model].contextWindow && !next[model].maxOutputTokens) delete next[model];
    store.updateSettingsDraft({ modelLimits: next });
  };
  for (const [key, label] of [["contextWindow", "Model context limit (tokens)"], ["maxOutputTokens", "Model output limit (tokens)"]] as const) {
    const input = inputFor("", (value) => setLimit(key, value), saving || !limitModel);
    input.dataset.settingsModelLimit = key;
    input.type = "number"; input.min = "1"; input.step = "1";
    limitsCard.append(field(label, input, "Optional combined context and output overrides for this model and endpoint. Set both, or leave both blank."));
  }

  const workspaceBlock = document.createElement("div");
  workspaceBlock.className = "settings-workspace";
  const workspaceLabel = document.createElement("span");
  workspaceLabel.className = "settings-label";
  workspaceLabel.textContent = "Default workspace";
  const workspaceValue = document.createElement("div");
  workspaceValue.className = "settings-workspace-value";
  const workspaceName = document.createElement("strong");
  const configuredWorkspace = draft.defaultWorkspace;
  const usingAutomaticWorkspace = configuredWorkspace === null;
  workspaceName.textContent = usingAutomaticWorkspace
    ? "Atlas home (automatic)"
    : configuredWorkspace.name;
  const workspacePath = document.createElement("span");
  workspacePath.textContent = usingAutomaticWorkspace
    ? settings.defaultWorkspaceAutomatic && settings.defaultWorkspace
      ? settings.defaultWorkspace.path
      : "Save settings to use the automatic Atlas home."
    : configuredWorkspace.path;
  workspaceValue.append(workspaceName, workspacePath);
  if (settings.defaultWorkspaceError) {
    const workspaceError = document.createElement("span");
    workspaceError.className = "settings-hint settings-error";
    workspaceError.setAttribute("role", "alert");
    workspaceError.textContent = settings.defaultWorkspaceError;
    workspaceValue.append(workspaceError);
  }
  const workspaceActions = document.createElement("div");
  workspaceActions.className = "settings-workspace-actions";
  const choose = document.createElement("button");
  choose.type = "button";
  choose.className = "secondary-button";
  choose.textContent = "Choose custom folder";
  choose.dataset.chooseDefaultWorkspace = "";
  choose.disabled = saving;
  choose.addEventListener("click", () => void store.chooseDefaultWorkspace());
  const remove = document.createElement("button");
  remove.type = "button";
  remove.className = "text-button";
  remove.textContent = "Reset to Atlas home";
  remove.dataset.resetDefaultWorkspace = "";
  remove.disabled = saving;
  remove.addEventListener("click", () =>
    store.updateSettingsDraft({ defaultWorkspace: null }),
  );
  workspaceActions.append(choose);
  if (!usingAutomaticWorkspace) workspaceActions.append(remove);
  workspaceBlock.append(workspaceLabel, workspaceValue, workspaceActions);
  const workspaceCard = settingsCard("Default starting folder", "New chats use this folder unless you choose another. Existing chats keep their starting folder.");
  workspaceCard.append(workspaceBlock);
  workspaceSection.append(workspaceCard);
  modelSection.append(connectionCard, limitsCard);
  form.append(modelSection, compactionSection(store), connectionsSection, skillsSection, workspaceSection, permissionsSection);

  if (state.settingsErrorMessage) {
    const error = document.createElement("div");
    error.className = "error-notice settings-error";
    error.setAttribute("role", "alert");
    error.textContent = state.settingsErrorMessage;
    form.append(error);
  }

  const actions = document.createElement("div");
  actions.className = "settings-actions";
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "secondary-button";
  cancel.textContent = "Discard";
  cancel.dataset.discardSettings = "";
  cancel.disabled = saving;
  cancel.addEventListener("click", () => store.discardSettingsChanges());
  const save = document.createElement("button");
  save.type = "submit";
  save.className = "primary-button";
  save.textContent = saving ? "Saving…" : "Save changes";
  save.disabled = saving || !store.hasSettingsChanges();
  const draftStatus = document.createElement("span");
  draftStatus.className = "settings-hint settings-draft-status";
  draftStatus.textContent = store.hasSettingsChanges() ? "Unsaved changes" : "No unsaved changes";
  actions.append(draftStatus, cancel, save);
  form.append(actions);
  form.addEventListener("invalid", (event) => {
    const input = event.target;
    if (!(input instanceof HTMLElement)) return;
    const page = input.closest<HTMLElement>("[data-settings-section]");
    if (page?.hidden) store.selectSettingsSection(page.dataset.settingsSection as SettingsSection);
    const details = input.closest("details");
    if (details) details.open = true;
    input.focus();
  }, true);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    if (!saving && store.hasSettingsChanges()) void store.saveSettings({ stayInSettings: true });
  });

  panel.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      store.backToChat();
    }
  });
  let mcpPanel = mcpPanels.get(store);
  if (!mcpPanel) {
    mcpPanel = createMcpSettingsPanel(store);
    mcpPanel.updateContext(store.mcpContext(), state.activeSessionId);
    mcpPanels.set(store, mcpPanel);
    // The panel outlives the visible Settings page; track ownership even in chat.
    const ownedPanel = mcpPanel;
    store.subscribe(next => ownedPanel.updateContext(store.mcpContext(), next.activeSessionId));
  }
  connectionsSection.append(mcpPanel);
  let skillsPanel = skillsPanels.get(store);
  if (!skillsPanel) {
    skillsPanel = createSkillsSettingsPanel(store, store.skillContext(), state.activeSessionId);
    skillsPanels.set(store, skillsPanel);
  }
  skillsSection.append(skillsPanel.element);
  panel.append(heading, form);
  container.append(panel);
  updateSettingsChrome(container, state, store);
}
