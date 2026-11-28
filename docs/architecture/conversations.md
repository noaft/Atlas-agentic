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

At the start of a turn, project session events once into in-memory history,
excluding the current turn. Preserve their chronological order, prior user
messages, accepted supplemental input, assistant answers and relevant tool
requests/results. Include failed/stopped attempts, explicit errors and uncertain
outcomes. Exclude superseded assistant text, progress previews, timing/usage
metadata and arbitrary diagnostics from model history.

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

Compaction is disabled in active chat flows. There are no new memory checkpoints
or summary requests. The built-in task catalog has no compact action; legacy
compact endpoints return an actionable disabled error. Retain model preflight
and configured capacity checks before every inference, including retries and
control/tool continuations. An oversized protected history fails explicitly;
never silently drop earlier turns to make it fit.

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
