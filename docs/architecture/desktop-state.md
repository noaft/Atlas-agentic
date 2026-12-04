# Desktop session and UI contracts

Implemented contracts for chat state, native ownership, task dispatch, and IME.
Read [Live chat input](live-chat-input.md) for queuing, steering, and Stop;
read [Delegated agents](delegated-agents.md) for `/name task` dispatch.

## Inline tool activity

During desktop requests, show one current tool row below the pending assistant
message, using the newest requested tool rather than the most recently received
event. Older call results must not replace it. Keep status and expandable details
on that row, preserve its expansion across updates to the same session/call, and
collapse details when the call changes. Hide the live terminal immediately when
the newest tool succeeds, fails or is denied, including while the answer is still
streaming; never fall back to an older call. Keep the records for saved Activity.
Runtime statuses do not create tool rows.
Do not duplicate live activity in notices or render a growing live timeline. Keep
all session activity and saved records intact; the final answer replaces the live
row and retains the complete collapsed Activity disclosure.
Preserve an unchanged Activity disclosure, its open state, output scroll, and
keyboard focus when rebuilding the same chat. Do not transfer disclosure state
between chats or reuse it for changed activity records.

If a request fails after tools have run, retain captured Activity on its failed
assistant message in the owning in-memory session. Keep unfinished outcomes
unconfirmed; do not infer success or failure from provider failure. Activated failed attempts remain in the [session](sessions.md) and its computed
history/Activity view. Unaccepted sends remain transient and can be retried manually.

Wakeup-selected output is literal text unless the backend marks a complete,
untruncated JSON result from a process tool. Format those process results with
the same stdout/stderr positions, loss flags, and exit details as direct results.
Partial selections, ordinary log text, and JSON file contents stay literal.

## Built-in tasks

`src/tasks/mod.rs` owns built-in task discovery and validation, including the
`conversation.compact` task. Saved agent `/name task` commands retain their
separate native dispatch and reserved-name validation. Frontend calls continue
through `atlas-api.ts`; do not infer task execution from text submitted to Send.
See event compaction inspection below for depth, progress and read-only views.

## Workspace and session ownership

The desktop UI calls Rust only through `desktop/src/atlas-api.ts`. New chat is an
unsaved frontend draft. A turn remains staged until a valid response or direct
agent dispatch; initial failure stores no message. Once work begins, its session
is the sole authoritative record, including failed/interrupted work. An ask
result may include `failure` together with saved metadata: bind its native scope
and retain this ID, show the failure, pause queued input, and allow a manual next
message to continue with the recorded evidence. Never mark this as task success
or automatically resend it. A saved interrupted reply remains in subsequent UI
history rather than being filtered as an unsent message.

New chats choose their draft folder, then Settings default, then the home Atlas
folder. Atlas checks that the automatic workspace path is valid Unicode before
creating directories, then validates and canonicalizes the created workspace.
Saved continuations use session-owned workspace and permission metadata,
ignoring conflicting frontend paths. CLI starts in its current directory.
Independent chats may run concurrently; one request owns each saved chat. Keep
stable frontend session identities, drafts, focus, scroll, approvals and callback
rejection during navigation. Metadata failures after publication retain the saved
identity and surface a persistence warning. Blocking work runs on workers; do not
broaden frontend OS permissions. See [session storage](sessions.md) and
[live input](live-chat-input.md) for staging, cancellation and queue contracts.

Compaction source-turn drafts and completed out-of-order siblings stay in
shared native conversation-owned RAM and are not
sent through frontend state or persisted as chat messages. Stop discards the
owning conversation's draft only after native request/scope validation. Saved
conversation deletion clears its draft; restarting the app loses all pending
drafts. No additional frontend permissions or autonomous model calls are added.

## Native text input

Keep the chat textarea stationary and browser-owned for native Vietnamese/IME
input. Never collapse its live height to zero for measurement or rewrite an
unchanged draft. Measure auto-height in a hidden, inert mirror and defer live
layout changes while composition is active. Composition lifecycle, per-event
isComposing and key code 229 must all guard Send and slash tasks. Native input,
backspace, replacement and paste must remain unmodified; do not implement Telex
conversion in JavaScript. Clear cancelled composition state on blur and session
changes without erasing text, and remove measurement/listener resources on
unmount. Browser composition checks do not establish Windows UniKey acceptance;
report native verification separately.
When debugging through WSL, identify whether the window is a Linux app through
WSLg or a native Windows app. If host interop is available, test the actual
Windows UniKey path instead of declaring Windows testing unavailable. Compare
with an ordinary native GTK input to separate bridge failures from editor bugs.
For the reproduced WSLg backspace-without-Unicode case, UniKey's global clipboard
Unicode compatibility option worked; disclose any IME preference changes and
clipboard implications. Do not bypass Windows Application Control to run an
unsigned test build, and do not add JavaScript Telex conversion to mask a broken
OS input bridge.

## Frontend capabilities

Keep native platform access narrow. Folder selection uses
`@tauri-apps/plugin-dialog` with `dialog:allow-open`, and the fullscreen
control uses only `core:window:allow-set-fullscreen`; do not add shell,
process, or unrestricted filesystem permissions to the frontend.

## Event compaction inspection

The compact task accepts `depth: normal` (default) or `deep`. The slash task
selects normal; the saved summary disclosure offers **Compact further** for a
bounded deep operation. Ordinary Send still sends literal text. Busy chats reject
manual tasks, and native ownership/workspace resolution precedes provider work.
The summary disclosure shows Target and action/change records with native IDs,
input before/after and checkpoint or soft-budget warnings. Legacy summaries
retain their source event ranges and structured claims. Inspection does not
alter the raw transcript.
`load_compaction` reads the session projection on a worker through `atlas-api.ts`.
Inspection responses are session/generation scoped; a late background response
cannot replace another chat's disclosure or drafts. Summary usage remains separate
from the latest chat-model context reading.

## Compaction settings

Settings → Compaction exposes the full event compaction policy. **Global** edits
the policy inherited by models without their own policy. **Selected model**
edits the model and endpoint chosen in Models & providers. Save a new endpoint
before editing its model policy so Atlas can use the native source identity.
Resetting the global policy restores the agent defaults. Clearing a model policy
restores global or agent inheritance. Both actions remain drafts until Save
changes. Discard restores all saved policies along with the other Settings
drafts. Automatic compaction is opt-in by default. The bundled policy starts at
a 90% trigger, a 20% compact context budget, a 10% chunk budget, a packing factor
of 2, an 80% headroom target, up to two selection rounds, up to four continuations,
and at most 12 jobs per operation.

Compaction Settings expose source-turn token budget and outbound request batch
size separately. Continue/done belongs to one source turn, not the dispatch
batch. Source-ordered publication and Target reconciliation remain native work.

Compaction Settings include **Mask older thinking during compaction**
(`mask_thinking_on_compact`, default true), globally and by source/model. This
changes admitted compaction only; ordinary inference keeps thinking and tools.
Compact discards older thinking directly and protects the latest thinking and
its tools. The automatic-compaction switch still controls automatic admission.
Saved policies lacking the field use the bundled default. Clearing a
model override inherits the global/agent policy without changing another scope.
