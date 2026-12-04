# Atlas architecture

Atlas is a desktop-first assistant with a CLI and desktop app sharing the same
runtime. The central design question is how to keep a long task coherent while
models, tools and user instructions all change over time.

These pages explain the implemented system, its reasons and its tradeoffs. They
are not an inventory of modules, provider adapters or protocol fields.

## Read the system as a flow

```mermaid
flowchart LR
    User[User input] --> Runtime[Owned agent turn]
    Runtime --> Context[Prepare and count context]
    Context --> Model[Model response]
    Model --> Runtime
    Runtime --> Tools[Authorize and manage tools]
    Tools --> Evidence[Results and notifications]
    Evidence --> Runtime
    Runtime --> Journal[Session events]
    Journal --> Views[Chat and activity views]
    Journal --> Context
    Context -->|when compaction runs| Compact[Mask old thinking and compact evidence]
    Compact --> Checkpoint[Validated checkpoint]
    Checkpoint --> Context
```

The model proposes what to do. The runtime owns authorization, execution,
conversation state and the decision to admit another model request. A useful
answer therefore depends on recorded outcomes, not only on generated text.

| Topic | Design question |
| --- | --- |
| [Events and storage](events.md) | How can one history support chat, tool evidence, recovery and model context? |
| [Tool management](tools.md) | How can tools run concurrently without losing ownership, results or cancellation? |
| [Live chat](live-chat.md) | How can the user change direction while work is still running? |
| [Compaction](compaction.md) | How can the next request fit without confusing goals, completed work and unknown outcomes? |

## Boundaries that matter

A conversation owns its workspace and permission mode. An agent turn operates
inside that native ownership. Child agents receive explicit tool grants and a
bounded task or frozen parent snapshot; their events retain their own identity
under the chat. Reusable agents and direct slash dispatch are implemented.
Automatic top-level routing remains planned.

Durable evidence, the visible conversation and model context have different
jobs. Views can omit previews, shorten selected output or use compact records
without erasing the original journal. A summary does not establish permissions
or prove that a contemplated action happened.

The same boundaries let CLI and desktop share behavior. Provider adapters,
configuration and UI plumbing support these flows; they do not need separate
architecture chapters merely because they have implementation files.

## Benefits and limits

Ownership and ordered evidence make failures inspectable and keep a model retry
from becoming an accidental action retry. Budget checks and bounded reads limit
how much evidence enters a request. Atomic publication separates useful saved
work from incomplete attempts.

These choices do not make summaries lossless, undo external side effects or
prove that every workload becomes faster or cheaper. The
[compaction evaluation guide](../guides/compaction-evaluation.md) describes how to
measure those tradeoffs separately from correctness tests.

For schemas, API behavior, defaults and implementation constraints, use the
[implementation contracts](../README.md#implementation-contracts).
[Decision history](../decisions/README.md) explains earlier approved designs and
which parts have been superseded.
