# Session-derived conversations and context

Implemented contract: one dated session JSON is the authoritative chat record.
See [sessions](sessions.md) for storage, leases, atomic publication and migration;
[live input](live-chat-input.md) for steering and Stop.

## One source, computed views

`ConversationStore` remains the CLI/desktop API boundary but is a projection over
session metadata and ordered events. New chat data is not written to
`conversations.json`, `conversations/<id>.jsonl`, `activities/` or `memory/`.
Titles, original creation time, workspace and permission mode belong to the
session. Message counts, displayed messages and Activity are computed views.
Legacy sidecars are read/imported without deleting the originals. Saved native
metadata remains authoritative over frontend paths and model arguments.

A submitted turn is staged in memory. Until a complete protocol-valid model
response is accepted, the session's durable contents do not change. An initial
transport/preflight failure, malformed-only replies, or Stop before acceptance
leaves no new saved message. Coordination locks may exist without a chat document.
The UI retains the failed send for manual correction/resending.

A valid model reply activates atomic publication before a tool can be authorized
or executed. Direct agent dispatch publishes its tool request before delegation.
After activation, user input, completed tool evidence, model errors, partial
answers and terminal turn state remain in the session even if the turn fails.
The result includes saved metadata and an optional `failure`; failure is not a
successful task outcome. Desktop binds the saved identity, pauses queued input
and shows the error. CLI prints the saved identity and exits unsuccessfully.
No inference or action resumes after exhaustion, final, Stop or restart without
another user request. Never replay completed actions to reconstruct context.

## Building model input

At the start of a turn, index the journal in RAM. Append new records to the index at each inference boundary. Preserve their chronological order, prior user
messages, accepted supplemental input, assistant answers and relevant tool
requests/results. Include failed/stopped attempts, explicit errors and uncertain
outcomes. Exclude superseded assistant text, progress previews, timing/usage
metadata and arbitrary diagnostics from model history.

Protocol-accepted provider reasoning text is retained separately from visible
answers. The default `mask_previous_cycles` policy keeps only the latest accepted
model/thinking cycle per owner in ordinary model context. Earlier reasoning and
consumed successful tool calls/results are omitted before provider counting;
user messages and assistant answers remain. The current continuation follows the
same window, including within one chat turn. An accepted cycle without reasoning
also clears the previous reasoning from context. Native pending, unobserved, failed,
unknown and explicitly bounded/unrecoverable evidence remains protected. A
successful read does not turn a failed command into a successful command.

Masking is a deterministic view, not a summary job. It can avoid compaction when
the selected request fits; normal token limits and compaction remain the fallback.
Raw journal events, source fingerprints and original compaction inputs are
unchanged. Existing Target/records stay visible. An explicit policy value of
false restores ordinary full-cycle context. Global and model overrides use the
same Compaction Settings precedence. No actions are replayed to recover omitted
evidence, and masked raw fields do not become fork read grants.

Subsequent requests, including continuations of the current turn, receive
retained reasoning as labelled historical deliberation. Counts include it and record extraction
can preserve its decisions/plans without treating them as completed work. It is
not displayed as a chat message; metadata-only `thinking` events remain excluded.
Only text returned by the provider is available; hidden/encrypted reasoning state
is not reconstructed. See [provider contracts](model-providers.md#returned-reasoning-text).

Historical tool evidence is explicitly labelled as data. A recorded start without
a result means unknown outcome, never that the action did not happen. Model-call
failure does not invalidate preceding successful tool results. Child run evidence
retains its originating run identity. The shared historical-context guidance is
configured in `config/session-context-prompt.md`.

Each inference combines this history snapshot, current user input or live
continuation, the current system prompt, effective tool catalog and active-turn
images. No raw session file is sent to the model. Current continuations still
carry exact selected tool results without repeating side effects. Screenshot
bytes remain in memory only. Session artifacts redact registered credentials;
explicitly bounded evidence is labelled when truncated. User/assistant transcript
text must fit configured event/session limits rather than be silently truncated.

A saved chat supports normal and deep event compaction. Normal counts the full
idle request with its effective model and tool catalog and reserves space for
a new input. When the request and compact context fit their targets, normal
compaction returns without generation or a checkpoint write. Deep can attempt
more compaction within the same limits and under the same pin rules.
Compaction uses the effective model with an isolated prompt and no tools.

The compact context contains a Target and records. The Target tracks the goal
and current constraints. Each record describes an action and what changed.
Atlas assigns record IDs and derives source coverage and native facts from the
session. Consecutive eligible historical events are packed across conversation
turn boundaries into compaction source turns, each with a default 10% token
budget. Pins, source coverage, owners, steering and active/historical boundaries
remain protected. An outbound request batch schedules independent source turns;
its default maximum size is 3 and is configurable in User Settings.

Each response contains a local Target and new records, with an optional
`signal: continue | done` for its SOURCE TURN. Missing signal means done and
accepts valid records without a repair call. Invalid signal values or truncated
responses remain errors. Continuations keep that turn's
sources and its own receipts; completed siblings are not resent. Final response
records are accepted before the turn closes. Apply all sibling results serially,
then reconcile independent Targets in bounded source-ordered windows before
publishing, preserving fold progress across explicit operations. Only a
contiguous completed prefix at an original-item boundary replaces raw coverage.
Malformed/truncated pages add no records and use bounded repair feedback.

Conversation-owned RAM retains unfinished turns and completed later siblings.
Explicit later operations can reuse matching drafts; Stop, deletion, eviction,
restart or incompatible source/authority/provider/model/request/policy changes
invalidate them. A verified prefix published by the same operation rebases
remaining ranges without dropping later receipts or resending completed turns.
No background generation resumes after final. Complete earlier turns can survive
later failure only through validated reducing checkpoints whose entire request
fits. See [record generation](record-generation.md) for scheduler, reconciliation,
limits, cancellation and RAM ownership.

Record selection runs when the compact context exceeds its soft budget.
Keep preserves record IDs, Drop removes derived content, and Join replaces
records with new native IDs. Atlas validates the decisions against the supplied
IDs, retains Target obligations and native status anchors and checks the whole request before
publishing. The session retains original events. A verified request can still
fit when protected context or operation limits prevent reaching the soft budget.
The result and summary inspection report the overage. Source chunks and Join
groups preserve parent/child owner boundaries and chronological placement. A
successful execution read never changes a failed execution into success.

Automatic compaction is opt-in. The defaults trigger at 90% of the effective
input budget, use a 20% soft compact context budget and a 10% soft source chunk
budget, and allow up to two selection rounds. The shared operation defaults to
12 model attempts across extraction/reconciliation/retries, up to five additional
transport attempts per request, and a 120-second
deadline. Desktop Compaction Settings can override all controls globally or by
provider source and requested model. CLI and desktop use the same saved policy
and prioritize the scoped policy, global policy, then agent defaults.
Capacity and token accounting must be available to verify fit.
See [provider Settings](model-providers.md#compaction-policy-settings).

A transient failure during the initial token count retries the same source
prefix. After counting succeeds the planner applies the session safety margin,
checkpoint recovery checks and automatic compaction policy. Native steering
starts a new selection. After failed automatic compaction, retrying the fallback
count still requires a verified fit against the latest prior frontier and raw
tail before inference.

A checkpoint can replace earlier history and selected active-turn output.
The provider receives the replacement at its logical position. The raw transcript
and execution records remain available. Current input and pending wakeup controls
remain in the live envelope. The planner rechecks the complete final request,
including newer worker state. If a summary fails and the original request fits,
chat can continue with a warning. An overflow stops before chat inference. A nonreducing proposal consumes its job budget and leaves previously useful candidate nodes staged.
Further transport attempts reuse the staged candidate and failed eligible
sources are suppressed for the turn until the selection changes.

## Progress, titles and failures

Validated tool-call `message` text remains inline progress; previews are transient.
Activity is computed from session events, including failed work and model errors.
Preserve tool outcomes, interrupted markers, durations and available usage in
this view without persisting another Activity file.

After a first successful ordinary answer, title generation remains one no-tool
request using the configured title prompt. Failure leaves the fallback title;
manual rename remains authoritative. Incomplete/direct turns do not request a
title. Any failure after activation retains the saved identity, including a failed
display sink or a poisoned/oversized journal update. Preserve the last published
metadata and show incomplete persistence warnings rather than encouraging action
replay. Terminal failures include their safe reason in the session.

Model/provider failures and retry exhaustion are recorded with their phase and
attempt. Malformed protocol receives bounded repair feedback; default repair
budget is five additional attempts unless the agent explicitly sets a limit.
The pending request/tool results remain stable through repair. Reset partial
streamed output before a replacement response; superseded text stays excluded
from future context. Provider transport retries are specified in
[model providers](model-providers.md#inference-retries).

Diagnostics remain a separate bounded technical log. Never copy prompts, raw
responses, tool payloads, screenshots or credentials into it. See
[sessions and logs](sessions.md).
