# Live chat and changing direction

A user should be able to add information or change direction while Atlas is
working. That requires more than keeping the input box enabled: the runtime has
to decide which instruction owns the next action.

## Input follows the active phase

| User action | What happens |
| --- | --- |
| Send while Atlas waits for a tool, approval or another safe boundary | Add the message to the active turn |
| Send while the model is generating | Queue it for the next idle-model boundary |
| Steer a queued message | Accept that message now, interrupt the current inference if needed, and regenerate |
| Stop | Freeze the displayed answer and request cancellation of the turn |

Queued messages normally join the active turn at its next safe boundary. If it
has already sealed, unapplied messages move to the next turn. Stop and request
errors pause the queue; resuming is explicit. Each chat keeps its own queue and
draft, and switching chats does not transfer ownership.

This makes an ordinary send predictable while keeping Steer available when a
correction should interrupt the current response immediately.

## The important boundary is before an action

```mermaid
sequenceDiagram
    participant User
    participant Runtime
    participant Model
    participant Tool
    Runtime->>Model: Request using accepted instructions
    User->>Runtime: Steer with a correction
    Runtime-->>Model: Interrupt obsolete inference
    Runtime->>Runtime: Accept correction and discard stale proposal
    Runtime->>Model: Prepare one fresh request
    Model->>Runtime: Revised tool request
    Runtime->>Runtime: Recheck input and authorization
    Runtime->>Tool: Execute the current approved action
```

The runtime checks accepted input around context preparation, model responses,
approvals and immediately before action dispatch. A new instruction supersedes a
stale proposed action. It does not roll back tools that already ran. Existing
managed work remains available for inspection or cancellation under the new goal.

Steering restarts inference, not the entire execution history. There is no second
simultaneous local inference for the same owner. Interrupting a local request does
not guarantee when a remote service stops computation or billing.

## Stop preserves what was actually shown

The desktop captures which displayed answer prefix the user stopped. The backend
validates that cursor against its own response, rather than trusting replacement
text from the UI. Late chunks and callbacks cannot extend the stopped answer or
attach themselves to another request.

The visible response freezes immediately, but cleanup remains cooperative. A
completed side effect stays completed. After persistence activation, the retained
answer and interrupted outcome remain part of the conversation. An initial send
that never reached acceptance can still be discarded without changing saved
history. Window teardown and transport loss are separate failure paths, not
implicit user Stop actions.

## Receipts and snapshots keep races understandable

Input identity prevents the same accepted message being added twice after a
receipt transport error. Native request identity and response epochs reject
stale callbacks. The final seal and input acceptance coordinate so a late message
cannot silently disappear into a finished turn.

Each logical inference uses a stable snapshot of context and selected tool
results. Transport retries reuse it. Steering creates a fresh snapshot, allowing
the accepted correction and newly available evidence to participate without
replaying earlier actions.

The benefit is responsive control with an explainable order of actions. The
limits are intentional: queues are bounded, remain in memory, and do not resume
across restart. Stop cannot undo external effects, and cancellation is not an
instant guarantee that every worker has exited.

Detailed contracts: [live input and Stop](../contracts/live-chat-input.md),
[desktop ownership](../contracts/desktop-state.md).
