# Model provider and settings contracts

Implemented contracts for `src/models/`, provider profiles, model discovery,
and usage display. See [configuration examples](../guides/reference.md#settings-and-access).

## Adapters and profile migration

Atlas supports provider IDs `deepseek`, `openai`, `anthropic`, `gemini`, and
`openai-compatible`. `config/providers.toml` holds endpoint, environment-prefix,
API-version, and default output-request settings; do not infer model catalogs or
capacities from names. Native OpenAI uses Responses with remote storage disabled,
Anthropic uses Messages, Gemini uses generateContent, and custom compatible
endpoints use Chat Completions. Keep their payloads, finish reasons, image formats,
and usage normalization inside `src/models/`, behind `ModelProvider`.
`prompt.rs` renders shared Atlas tool/memory instructions; `sse.rs` frames streams.
Provider-native tools do not execute outside the existing Atlas runtime protocol.

Settings version 2 adds a selected provider and independent profiles. Retain the
legacy DeepSeek fields as a compatibility boundary; targeted DeepSeek updates
synchronize them. Loading version 1 migrates only in memory, binding old limits
to the original endpoint; explicit settings updates publish version 2 atomically.
Never overwrite unsupported future versions. `ATLAS_PROVIDER` overrides the saved
selection, then the agent supplies a fallback. Provider prefixes `DEEPSEEK`,
`OPENAI`, `ANTHROPIC`, `GEMINI`, and `ATLAS_COMPATIBLE` support `_API_KEY`,
`_BASE_URL`, and `_MODEL`; one provider's variables never configure another.
Only compatible endpoints can opt into keyless requests. API keys must not appear
in settings views, Debug output, provider errors, or conversation artifacts.

## Returned reasoning text

`ModelResponse.reasoning` carries optional provider-returned text separately from
`content`. DeepSeek and compatible streams collect `reasoning_content`, Anthropic
collects exposed thinking blocks, Gemini collects text parts marked `thought`,
and OpenAI collects reasoning-summary text deltas when supplied. Only answer text
is sent to the visible output callback or parsed as Atlas tool protocol. Do not
invent reasoning, extract it from answer text, decode opaque provider items, or
infer support from model names. This does not enable thinking or request new
provider options; provider-hidden reasoning/encrypted reasoning replay remains
outside this textual-context feature.

After protocol acceptance, the runtime retains nonblank reasoning for subsequent
requests. Ordinary inference retains it until compaction publishes an omission
or summary. Thinking discarded during compaction is not sent to the summarizer
or replayed as native encrypted/provider reasoning state. Source projection and
normal provider payload builders include retained
labelled historical data in token accounting; record extraction can use reasoning
when compact-time masking is disabled. Private session
storage applies normal bounds/redaction; diagnostics contain no reasoning text.
Failed, interrupted, steered-away and protocol-invalid replies do not commit
reasoning. Reasoning-only replies still fail the existing completion checks.
Summary jobs do not create chat reasoning events or additional requests.

## Settings and model discovery

Desktop Settings uses separate Models & providers, MCP connections, Skills, Workspace,
and Permissions pages. Category navigation and Back to chat preserve per-provider
drafts in memory; Save changes stays on the selected page and Discard resets all
Settings edits. Preserve mounted fields, keyboard focus, category scroll positions,
and the asynchronous MCP and Skills panels during navigation and background chat updates.
Desktop Settings supports
transient model discovery without persisting credentials or selecting a model.
Manual model IDs remain usable after discovery errors. Provider catalog responses
carry source identity per model and use generation tokens to reject stale results.
A model change must validate the current source before saving. Keep optional
request capabilities explicit; omit unsupported/unknown sampling fields. Output
request defaults are configurable and are never interpreted as model capacity.

## Source identity and capacity

Provider source identity hashes provider ID plus normalized base URL, excluding
credentials. Scope model-limit overrides and new usage readings to that source.
Usage preserves the requested model ID when an API returns a dated alias target.
Legacy source-less readings remain readable but are not shown as attributed usage.
Input-only limits are separate from combined context limits; never add independent
input/output maxima to invent combined capacity. Keep unknown capacities unknown.

## Preflight token counting

Before each chat inference, including tool/wakeup continuations and protocol repair,
context preparation counts the current provider payload. Native OpenAI uses
`POST /responses/input_tokens`, Anthropic uses `POST /messages/count_tokens`, and
Gemini uses `POST /models/{model}:countTokens` with `generateContentRequest`.
Count projections reuse inference payload builders: memory, selected history,
system instructions, Atlas tool catalog, activity, current continuation/steering
and images are included. Atlas tools remain runtime-protocol text, not native
provider tools. OpenAI text-format configuration is forwarded when present.
Anthropic counts remain marked estimated; count results are not billed chat usage.

These count requests use the configured provider endpoint and credentials; no new
service or tokenizer dependency is required. A single-entry in-memory cache stores
only a SHA-256 payload digest and numeric result, never raw prompts or images.
Changed input invalidates the cache. Count HTTP errors, malformed/missing counts,
and oversized responses fail visibly before inference; there is no silent fallback
for native providers. Requests have a 120-second timeout, a 64 KiB response bound,
no redirects or automatic retries, and cooperative cancellation during send/body
reads. Stop and steering interrupt preflight; steering recounts the updated input
before starting inference without replaying tools.

DeepSeek and custom OpenAI-compatible endpoints retain their explicitly estimated
byte budgets; image accounting there remains unsupported. No count API is assumed
for an arbitrary compatible endpoint. Counting still runs when model capacity is
unknown, but cannot establish that the request fits until limits are configured.
Known combined capacity reserves output before inference; counts cannot predict
future generated output. Raw tool results retain existing bounded reads and are
counted when included in the next request, not predicted before executing a tool.
Provider count APIs are also used by existing summary-budget probes.

Official API references: [OpenAI](https://developers.openai.com/api/docs/guides/token-counting),
[Anthropic](https://platform.claude.com/docs/en/build-with-claude/token-counting),
[Gemini](https://aistudio.google.com/api-reference/tokens/count-tokens),
[DeepSeek offline counting](https://api-docs.deepseek.com/quick_start/token_usage/).

An adapter may publish independent input/output maxima from selected model
metadata through `independent_token_limits`. The event planner enforces the
input limit even when the provider publishes no combined window. Independent
maxima never imply a combined capacity.

## Compaction source identity

ModelProvider and Agent expose an optional non-secret `model_source` identity.
Production adapters report the configured provider and normalized endpoint hash;
LocalAgent forwards it without inferring identity from a model name. Compaction
uses it with requested model, limits, request/policy and source fingerprints to
validate passive RAM drafts. Unknown identities permit continuation within one
operation but disable cross-operation draft reuse. No credentials are included.

## Summary generation

The agent and provider expose `summarize_with_control` for compaction. All five
production adapters poll the caller's interruption predicate while awaiting
response headers and each body chunk. An interruption drops the pending HTTP
request and returns a non-retryable error. The same transport classifies temporary
HTTP and network failures for the caller and never retries a request itself.
Implementations that supply only the synchronous `summarize` method inherit
interruption checks before and after that call.

Each summary sends the configured instructions and one historical input with an
explicit output limit. The request contains no tools or images. The adapter
returns visible text, finish reason and optional provider usage, excluding
private reasoning. DeepSeek disables thinking for this request.

Summary request batches use ModelProvider/Agent `summarize_batch_with_control`
with one ordered per-request Result. Production adapters overlap admitted summary
HTTP requests on one current-thread runtime, poll caller cancellation without
requiring Send/Sync, and finish/drop every request before returning. Custom
providers have a sequential fallback. Runtime `request_batch_size` (default 3,
range 1..128) controls admission alongside the shared job budget; it is available
in global and provider/model-scoped User Settings. Batch API support does not
imply a provider-specific offline Batch service or alter normal chat inference.

## Usage display

Model discovery preserves optional provider-reported `contextWindow` and
`maxOutputTokens` limits in the shared model catalog. Model options contain names
only; a compact context ring beside Send exposes exact used/max token details
on hover, focus, or tap. The ring uses the latest chat-model call's reported
input plus output usage, never the sum of repeated calls or the title-generation
request. Input already includes system instructions, selected history, tools,
and the current request; cached and reasoning breakdowns are subsets, not extra
tokens. Carry optional usage through typed model responses and runtime events,
and save it with successful activity turns. Restore only the newest saved turn's
reading, and show an em dash when usage is absent or belongs to another selected
model. Maximum context includes input and output. Missing or zero limits remain unknown; do not infer limits from
model names or use hard-coded capacities.

## Inference retries

Provider adapters classify transient transport failures and HTTP 429/5xx behind
`ModelProvider::is_retryable_error`; the runtime never guesses from provider
names or matches arbitrary error messages. Unknown errors, authentication,
validation, refusal, cancellation and capacity failures fail immediately.
DeepSeek output-limit/provider-abort outcomes are permanent; resource shortage
and early stream termination use the transient retry path. Transport frame-read
failures include reqwest decode errors, distinct from malformed SSE/JSON.
Transport-level automatic retries remain disabled.

`config/model-retry.toml` configures five additional attempts per logical model
call (six including the original), with exponential delays starting at 250 ms,
25 percent positive jitter, capped at 8000 ms. Backoff checks cancellation,
steering and journal health at least every 25 ms. Tests inject zero-delay policy.
A valid accepted reply renews the budget for the next logical call. Preflight
network errors use the same retry budget; they never dispatch a tool.

Each failed call records safe model-error metadata in its staged/active session.
Before another attempt reset any partial displayed answer, retaining it as
superseded evidence only for an already active session. Retries preserve the
pending context and completed tool results and never invoke tools again. After
exhaustion preserve activated incomplete work, return failure with its saved
identity, and wait for user input. No retries after Stop/final/restart.

## Compaction policy settings

`max_continuations` bounds additional accepted generation turns for a fixed
source turn within one explicitly authorized operation. Repairs reuse
`max_retries_per_job`; every inference, including transport retries, also
consumes `max_summary_jobs`, and all calls share the operation deadline.
Continuations recount fixed sources, accumulated receipts and protocol overhead.
A later explicit operation gets fresh configured limits; no internal loop resets
them. Existing global and provider/model-scoped User Settings apply unchanged.

The optional `compaction` settings record stores a global policy and independent
policies keyed by provider source ID and requested model ID. Policy fields use
the same snake_case names as [the bundled policy](../../config/event-compaction.toml).
Missing policies inherit. Runtime construction selects the requested model's
saved policy first, then the saved global policy, then the agent definition.
CLI, desktop, and child runtimes share this precedence. Each runtime keeps its
resolved policy for the active request. Newly constructed runtimes use saved
edits. Changing the endpoint or requested model selects that identity's policy
without carrying over another scope's overrides. Settings updates validate and
publish atomically, and a targeted change or clear preserves all other scopes.
