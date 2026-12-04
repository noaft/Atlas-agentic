# Session journals and diagnostic logs

Each saved chat owns one dated JSON document. Its metadata identifies the
conversation, title, workspace and permission mode. Its ordered events supply
the desktop transcript, activity and model context. The CLI and desktop share
the same projections in `src/sessions/` and `ConversationStore`.

## First send, identity and storage

A send stages its turn and model attempts in memory. A valid model response
activates persistence. A direct dispatch activates persistence at its tool
request, before authorization or execution. Activation atomically publishes
the staged records and native metadata together. An initial failure or Stop
before acceptance discards the pending turn. For a saved chat this leaves the
previous session document byte-for-byte intact.

The first send determines the filename and date. The default timezone is local.
The configured `utc` option uses UTC. The session keeps its original timestamp
and offset across restarts and timezone changes.

```text
sessions/
  .locks/
  YYYY/MM/DD/HHMMSSffffff_<session-uuid>.json
trash/<session-uuid>.session
logs/atlas.jsonl
```

The directory is relative to the platform data root or `ATLAS_DATA_DIR`.
Dated files are directly discoverable by UUID. A hash of the native draft owner
is stored in the session metadata so the same draft can find its activated
session after a failed send. Session and draft locks coordinate writers.
`ConversationStore::list` and `load` can read an atomically published snapshot
while another caller holds the write lease. Deletion moves the complete session
to `trash/<uuid>.session` under the lease.

The document has a top-level version, `metadata` and `events`. Both V2 and V3 are readable. A maintenance start or publication of selected evidence, its receipt or a checkpoint uses V3. A normal manual no-op leaves a V2 file byte-identical. Each event
carries a schema version, session and turn IDs, a contiguous sequence number,
UTC timestamp, kind, data and truncation marker. Session metadata includes
`firstSentAt`, `activeTurn`, `lastFinishedTurn`, `lastSequence` and
`contextCursor`. The native `conversation` metadata stores display and
authority fields. Technical diagnostic logs and managed execution evidence retain
their existing dedicated storage; they are not additional chat projections or a
source of model history. Explicitly opened journals and older traces can lack this
optional field.

## Publication boundaries and recovery

| Event | Meaning |
| --- | --- |
| `turn_started`, `user_input_accepted` | Original and subsequently accepted user inputs. |
| `thinking` | A completed model attempt with model/call ID, timing, usage and outcome; no reasoning text. |
| `model_reasoning` | Bounded, redacted provider-returned reasoning text for a protocol-accepted reply, correlated by call ID. |
| `model_error` | Safe error details and retry status for the failed attempt. |
| `response_accepted` | The runtime validated the response protocol. |
| `tool_call`, `approval_requested`, `tool_started` | Requested action and evidence of authorization or execution progress. |
| `tool_denied`, `tool_result`, `wakeup` | Denial, completed tool evidence or a later execution update. |
| `progress` | Validated progress associated with a tool request. |
| `assistant` | Complete or sealed partial text with succeeded, failed, stopped or superseded status. |
| `turn_summary`, `turn_finished`, `turn_recovered` | Usage, duration and outcome, including interrupted writers. |

Assistant streaming output and progress previews stay in memory. A reset seals
visible partial text as superseded. Stop uses the native display cursor to seal
the displayed prefix. A hard exit may lose text buffered since the previous
completed block. Child runs carry their run IDs and frozen parent context cursor
into their journal records. Their context preparation leaves the root cursor
intact. Screenshots stay in memory. Context records include only the image count.

After activation each completed block publishes to a private temporary file and
atomically replaces the previous JSON document. The default policy syncs the file
and its parent directory on Unix. An unfinished temporary file has no effect on
the published history. Clones share a mutex and an exclusive writer lease across
replacements. Explicit open or a later accepted turn records `turn_recovered`
for an unsealed prior writer. The recorded state leaves unconfirmed effects
unknown. Recovery starts no model requests and executes no tools. Journal errors
latch and block further mutations at checked runtime boundaries.

## Conversation and context projections

Provider-returned reasoning text is stored separately in `model_reasoning` after
response acceptance. It is excluded from transcript messages and streamed answer
previews. Ordinary model requests retain reasoning as historical deliberation,
not action evidence, until compaction publishes an omission or summary. With
`mask_thinking_on_compact`, older reasoning is discarded directly during compact;
the latest reasoning and its tools per owner remain raw and protected. Metadata-only
thinking events remain excluded. No reasoning is reconstructed for older sessions.

Cycle identity is RAM-only metadata derived from accepted calls and reasoning,
scoped by turn/run. Delayed tool results keep their originating request's cycle.
Unknown origins remain conservative. Full and incremental projection use the
same rules; cycle identity and mask eligibility do not change source fingerprints.
Checkpoint `maskedReasoningIds` records only eligible old `model_reasoning`
items, validated against the original source prefix and effective policy. Native
`thinkingMaskVersion` opts new checkpoints into latest-thinking pin semantics;
older checkpoints replay their original pin rules. Later publications preserve
validated inherited coverage while checking current pins on new coverage. A
mask-only checkpoint needs no generated nodes but must reduce the complete request.
Original event text remains in the journal. Masked IDs are excluded from history
read grants. Record generation sees only an omission marker with source identity,
never the discarded reasoning text, preserving ordered coverage and batching.
The context omission notice is configured in `config/context-cycle-mask.txt`.

Projection preserves ordered user inputs, assistant answers and failed or
interrupted turns. A failed turn without assistant content can display an empty
interrupted response with its recorded activity. A model request receives
earlier messages plus historical tool requests, outcomes, model errors and
execution updates. Rebuilding the projection excludes the current turn,
superseded replies, transient previews and diagnostic records. Started tools
with no recorded completion have an explicit unknown outcome. An ordinary new
send supplies the runtime's current permissions and authorization.

Context preparation records selection metadata, a history fingerprint, tool
catalog information, input digest, image count, model and output reserve.
`metadata.contextCursor.preparedEvent` identifies the root preparation.
Selected output has a stable event/field identity. The root records a bounded,
redacted `context_evidence` representation before the next inference and
renders that representation for the model. The preparation manifest records
the selected identity, SHA-256, execution revision and page cursors when
available. A protocol-valid, accepted inference records `context_observed`.
An omission marker has its own digest. Bounded native pages preserve execution status, revision and error information alongside the original and retained UTF-8 cursors. A failed page without a separate exact error anchor keeps its canonical body at preflight. A cancelled or superseded attempt
cannot acknowledge evidence.

A manual compaction holds the native session lease. Its separate maintenance
ID correlates `compaction_started`, a validated `compaction_checkpoint` on
success, and `compaction_finished`. Its lifecycle leaves the root prepared
cursor intact. After a crash an unfinished operation is recorded as interrupted
when a later writer is activated. Automatic work belongs to its current turn.
Before first chat acceptance, derived state stays staged in memory. Successful
summaries and failed attempts have separate maintenance usage records.

Checkpoints store versioned source digests, source event ranges, item coverage,
native facts, child digests, and ordered roots. Atlas reads schema 1 checkpoints
with their original structured claims. New record checkpoints use schema 2 and
store the Target, records with runtime IDs, and the native coverage that the
derived nodes replace. When selection drops a record from model context, the
checkpoint continues to cover the underlying source items. The raw transcript
remains available for inspection. Loading a checkpoint never regenerates it.

Incomplete record-generation source turns and completed later siblings are
passive backend-owned RAM state,
shared by clones of the owning ConversationStore/SessionStore. They are not
session events, checkpoints, history messages or diagnostics, and survive no
process restart. A short cache lease moves the draft into an operation; no cache
or journal mutex is held across provider calls. Eviction invalidates that lease
so an older worker cannot restore removed data. Only a contiguous completed source-turn prefix, including
records in every final `done` response, becomes replacement coverage through the
existing atomic checkpoint path. See [record generation](record-generation.md).

Each publication uses an atomic session replacement. On reopen, Atlas checks the
derived chain independently of the raw transcript. An invalid node, operation
field or predecessor produces an inspection warning. The outer native lifecycle
establishes ownership. The last verified frontier supplies context only after
a positive capacity and token check. See the [current compaction
contract](conversations.md#building-model-input).

## Existing data

Earlier dated JSON journals are accepted with their original event ordering.
Opening an older directory journal validates its numbered events and publishes
a dated JSON document alongside the original. If both copies exist, the old
events must be an exact prefix. Divergence or corruption produces an error and
preserves the evidence. The old session index can resolve a legacy draft alias. For a journal-only
draft, the most recent root turn context supplies its native workspace and
permission fields. Incomplete authority records fail visibly.

Legacy conversation indexes and history/activity sidecars remain readable.
A mutation or accepted send imports exact legacy messages, timestamps, activity
and native metadata into the dated session. Import aligns those messages with
recorded commit positions to preserve interleaved tool evidence. When an old
writer exited between saving its sidecar and recording its commit, import
matches the saved messages, outcome and timestamps to a single eligible turn.
Ambiguous matches produce a visible error and preserve the original files.
Standalone activity sidecars retain the order of tool evidence and steering
inputs according to their recorded timestamps. Sessions that
predate the journal import their transcript directly. Staging an import leaves
the original files untouched. Explicit deletion moves any legacy history, activity, memory and directory
journal to trash before moving the authoritative session. Removing the trash
later cannot revive the chat from a stale legacy index row.

## Limits and diagnostic correlation

Defaults live in `config/observability.toml`. `ATLAS_OBSERVABILITY_CONFIG`
selects a complete replacement policy. Session settings cover relative
directory, timezone, sync policy, legacy index size, event size, whole-session
size and per-field evidence bounds. `max_session_bytes` defaults to 64 MiB.
Protected user and assistant text is preserved in full within the configured
event and session limits. Oversized updates fail explicitly and retain the last
published snapshot. Shortened tool evidence carries a truncation marker.
Registered credentials and sensitive structured fields are redacted.

Diagnostics use one rotating `logs/atlas.jsonl` stream. `ATLAS_LOG_DIR` and
`ATLAS_LOG_STDERR` retain their existing behavior. Policy controls thresholds,
file sizes, backup count, field bounds and bounded lock waits. Session and turn
IDs correlate with request IDs. Diagnostic fields include sequence, kind,
call/model/tool identifiers and usage. Prompts, raw provider responses, tool
arguments/output, screenshots and credentials stay out of diagnostics.

Record checkpoints retain native execution identity, revision and status independently
of the read tool outcome. Historical schema-1 policies replay using their original
validation bounds; stricter current Settings bounds do not invalidate saved history.
