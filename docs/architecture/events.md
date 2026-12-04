# Events and storage

A saved conversation has one authoritative session document: native metadata
plus an ordered journal of events. Chat messages, inline activity and model
history are computed views of that source.

## Why events instead of separate histories

A long task contains more than user and assistant messages. A tool may start,
wait for approval, fail, finish after another response, or have an uncertain
outcome when the app exits. Saving only the final answer loses those distinctions.
Saving independent chat and activity histories creates another problem: they can
disagree after a partial write or crash.

Atlas records the meaningful boundaries in order. The native session identifies
the chat's workspace and permission mode; the model cannot change ownership by
putting a different path or chat ID in a request.

| Evidence | What it establishes |
| --- | --- |
| User input and accepted supplements | What the user actually requested and later corrected |
| Accepted model response and returned thinking | What the model proposed or considered |
| Tool request, approval and start | What was requested, permitted or started |
| Result, execution update and selected output | What evidence became available |
| Accepted context observation | Which selected evidence reached a valid model response |
| Assistant answer and turn outcome | What was reported, including failure or interruption |
| Compaction checkpoint | Which verified context replacement was published |

Thinking is deliberation, not execution evidence. A successful result read is
not proof that the underlying command succeeded. A recorded start without a
confirmed result remains unknown.

## One source, several useful views

```mermaid
flowchart TD
    Journal[Session metadata and ordered events] --> Chat[User and assistant transcript]
    Journal --> Activity[Inline tool and agent activity]
    Journal --> Input[Selected model history]
    Checkpoints[Published compact checkpoints] --> Input
    Results[Bounded execution result store] --> Selected[Explicitly selected evidence]
    Selected --> Journal
```

The transcript emphasizes the conversation. Activity explains what Atlas did.
Model context includes useful historical evidence and accepted thinking, while
excluding transient previews and superseded output. Compaction changes that
context view rather than rewriting what happened.

Large execution output has its own bounded evidence storage. The journal keeps
selected, bounded representations and references instead of duplicating every
log line into every request. Diagnostic logs are separate operational metadata,
not another source of conversation history. Screenshots remain transient and do
not enter saved history or diagnostics.

## When a send becomes durable

A new send is initially staged in memory. An initial model failure or Stop before
acceptance leaves the previously saved session unchanged. A valid response
activates publication before a requested tool can be authorized or run; direct
agent dispatch publishes its request before execution as well.

After activation, completed blocks remain durable even if a later model call
fails. Atlas does not need a successful final answer to preserve evidence of a
file change or failed command. Streaming previews are not saved token by token.
This limits write amplification, at the cost of potentially losing a transient
preview if the process exits before its next completed boundary.

The logical journal grows through ordered events. Physically, Atlas publishes a
private complete JSON snapshot using atomic replacement. It is not an append-only
JSONL file. Readers see a published snapshot, while writer leases and short
critical sections coordinate changes. This favors consistent recovery over
partial-file repair; whole-session size and publication work remain bounded.

## Recovery preserves uncertainty

Reopening validates the journal and its derived checkpoints. An invalid compact
replacement cannot silently overwrite the original evidence. Interrupted work is
marked accordingly, and the last verified context still has to fit before a model
request can continue.

Restart restores evidence, not live workers. It does not restart model calls,
replay a shell command or repeat an external action. This distinction matters
when a process completed an action but crashed before confirming its result.

The benefit is a history that can explain failure without inventing success. The
cost is retaining original evidence on disk even when model context has become
much smaller. Compaction is a context mechanism, not journal garbage collection.

Detailed contracts: [sessions and logs](../contracts/sessions.md),
[conversation projections](../contracts/conversations.md).
