import type { ChatState, CompactionPolicy } from "./types";

type NumericControl = [key: Exclude<keyof CompactionPolicy, "auto_enabled" | "mask_thinking_on_compact">, label: string, min: number, max: number];

export const compactionControls: NumericControl[] = [
  ["trigger_percent", "Automatic trigger (%)", 2, 99],
  ["headroom_percent", "Headroom target (%)", 1, 99],
  ["target_percent", "Fallback target (%)", 1, 98],
  ["compact_budget_percent", "Compact context budget (%)", 1, 100],
  ["chunk_budget_percent", "Source turn budget (%)", 1, 100],
  ["packing_factor", "Chunk packing factor", 1, 100],
  ["selection_rounds", "Selection rounds", 1, 2],
  ["max_continuations", "Maximum continuations per source turn", 1, 32],
  ["request_batch_size", "Compaction request batch size", 1, 128],
  ["recent_exchanges", "Protected recent exchanges", 0, 1000],
  ["recent_work_units", "Protected recent work units", 0, 1000],
  ["leaf_output_tokens", "Target and records output limit (tokens)", 1, Number.MAX_SAFE_INTEGER],
  ["merge_output_tokens", "Join output limit (tokens)", 1, Number.MAX_SAFE_INTEGER],
  ["max_summary_jobs", "Maximum compaction jobs", 1, 128],
  ["max_retries_per_job", "Retries per request", 0, 10],
  ["operation_deadline_seconds", "Operation deadline (seconds)", 1, 86400],
  ["next_input_reserve_tokens", "Next input reserve (tokens)", 0, Number.MAX_SAFE_INTEGER],
  ["safety_margin_tokens", "Safety margin (tokens)", 0, Number.MAX_SAFE_INTEGER],
];

export function validCompactionPolicy(policy: CompactionPolicy): boolean {
  return typeof policy.mask_thinking_on_compact === "boolean" && policy.target_percent < policy.trigger_percent &&
    compactionControls.every(([key, , min, max]) =>
      Number.isSafeInteger(policy[key]) && policy[key] >= min && policy[key] <= max);
}

type Scope = {saved: CompactionPolicy | null; override: CompactionPolicy | null; inherited: CompactionPolicy} &
  ({kind: "global"} | {kind: "model"; sourceId: string; model: string});

function modelScope(state: Readonly<ChatState>): {sourceId: string; model: string} | null {
  const {settings, settingsDraft: draft} = state;
  if (!settings || !draft) return null;
  const provider = draft.selectedProvider ?? settings.provider;
  const profile = settings.providers?.find(item => item.provider === provider);
  const activeProvider = provider === settings.provider;
  const source = activeProvider ? settings.source : profile?.source;
  if (!source || source.provider !== provider) return null;
  const normalized = (endpoint: string) => endpoint.trim().replace(/\/+$/, "");
  if (normalized(draft.baseUrl) !== normalized(profile?.baseUrl ?? settings.baseUrl)) return null;
  const activeModel = activeProvider ? settings.activeModel : profile?.activeModel;
  const overridden = profile?.environmentOverrides ?? settings.environmentOverrides;
  const savedModel = profile?.model ?? settings.model;
  const model = (overridden.includes("model") ? activeModel : draft.model.trim() || (!savedModel ? activeModel : ""))?.trim();
  return model ? {sourceId: source.sourceId, model} : null;
}

export function compactionSettingsScope(state: Readonly<ChatState>): Scope | null {
  const {settings, settingsDraft: draft} = state;
  if (!settings?.compactionDefaults || !draft) return null;
  const savedGlobal = settings.compaction?.global ?? null;
  const global = draft.compaction?.global ? draft.compaction.global.policy : savedGlobal;
  if (state.compactionScope === "global") {
    return {kind: "global", saved: savedGlobal, override: global, inherited: settings.compactionDefaults};
  }
  const identity = modelScope(state);
  if (!identity) return null;
  const {sourceId, model} = identity;
  const savedModels = settings.compaction?.models[sourceId];
  const saved = savedModels && Object.hasOwn(savedModels, model) ? savedModels[model] : null;
  const pending = draft.compaction?.models.find(entry => entry.sourceId === sourceId && entry.model === model);
  return {kind: "model", ...identity, saved, override: pending ? pending.policy : saved, inherited: global ?? settings.compactionDefaults};
}
