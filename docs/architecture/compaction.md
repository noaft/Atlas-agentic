# Compaction and thinking masking

Compaction makes the next model request smaller while retaining enough context
to continue the task. It changes the selected model history, not the original
session journal or the meaning of a tool outcome.

## Why compact events rather than only chat text

Most context growth during execution comes from tool evidence and repeated
reasoning. A summary of user and assistant messages alone can explain the goal
while missing what Atlas changed, which command failed, or what remains unknown.
A single prose summary also makes it hard to keep important old evidence when
newer but less useful output arrives.

Atlas retains two kinds of compact context:

| Part | Purpose |
| --- | --- |
| Target | The task's purpose, current constraints and decisions |
| Records | Short descriptions of meaningful activity and what changed or was found |

The runtime assigns record identities and keeps source coverage and native
status facts. The model writes the useful content, rather than inventing IDs or
deciding that a successfully read failed command must have succeeded.

## Count first, then decide whether to compact

Ordinary requests retain accepted thinking and tool evidence. Thinking is not
masked at every model call. Automatic compaction is opt-in and runs when the
configured request budget is under pressure; the user can also request compact
explicitly. Capacity and token accounting must be known before fit can be verified.

```mermaid
flowchart TD
    Prepare[Prepare complete next request] --> Count[Count against effective budget]
    Count -->|fits and no compact requested| Ordinary[Use ordinary context]
    Count -->|compact admitted| Mask[Drop eligible older thinking]
    Mask --> Protect[Keep latest thinking and its tools; protect required evidence]
    Protect --> Fit{Normal compact target reached?}
    Fit -->|yes| Verify[Recount and validate replacement]
    Fit -->|no, or deep compact| Records[Generate or reorganize records]
    Records --> Verify
    Verify -->|valid and fits| Publish[Publish checkpoint]
    Verify -->|failure| Prior[Use verified prior context only if it fits; otherwise stop]
```

With thinking masking enabled, compact discards older thinking directly and
keeps the latest thinking plus its tool cycle per owner. Discarded thinking text
is not sent to the summarizer. Older tool evidence remains eligible for normal
record compaction rather than being discarded just because it is old.

If masking alone reaches the normal compact target, no summary-model call is
needed. A successful checkpoint persists that omission; new thinking then
accumulates normally until another compact. Failed unpublished compact does not
change ordinary context. Disabling masking prevents future omissions, but does
not reverse already published lossy checkpoints.

## Source turns and request batches solve different problems

Eligible events are packed in source order by token budget, rather than divided
into a fixed number of equally sized event groups. Several short conversation
turns can share a source turn. Ownership, protected evidence and the boundary of
active work still constrain packing. Oversized sources are split into bounded
pieces instead of silently dropped.

A source turn is what one summarization request reads. An outbound batch is how
independent source-turn requests are scheduled together. Those requests can run
concurrently; the runtime applies their accepted results in source order through
one writer. Shared state is not locked during model calls.

A source turn can require more than one response. Its explicit continue signal
asks for another page using the same sources and accepted records; done closes
that source turn after keeping its final records. Missing signal means done.
Completed sibling turns are not resent just because another turn needs more
output or repair. Independent Target updates are reconciled in source order
before a contiguous completed prefix can replace history.

This avoids treating event count, source partitions, HTTP batches and output
continuations as the same unit. It also makes partial progress reusable without
pretending an unfinished range was fully covered.

## Keep, drop and join compact records

When the record context exceeds its soft budget, the model can keep useful
records, drop derived content or join related records. It judges relevance using
the current conversation and compact records, so age alone is not the eviction
rule. Important old evidence can survive while less relevant new detail shrinks.

Native validation checks identities, required status facts, coverage and the
complete resulting request. Current input, pending work and protected evidence
cannot be discarded just to hit a target. If a soft target cannot be reached,
Atlas can retain an overage only while the complete request still fits its hard
limit. Otherwise it stops before chat inference.

Generation has bounded jobs, retries, continuations and time. Matching unfinished
work can survive in passive memory for a later explicit compact, without
resending completed siblings. Stop and incompatible changes invalidate it;
restart does not restore it. Nothing keeps compacting in the background after a
final answer.

## Why checkpoints instead of rewriting the journal

A checkpoint records the replacement and its relationship to original evidence.
Publication validates the source prefix, predecessor, coverage and actual token
reduction. A later worker update requires a fresh fit check. Loading validates
saved replacements without asking a model to regenerate them; older checkpoints
retain their historical pin semantics.

This keeps recovery and inspection separate from a lossy summary. It costs disk
space and checkpoint bookkeeping. Compaction also adds latency and paid model
work when record generation is needed, and can still lose useful detail. Batching,
masking and reuse reduce avoidable work; they do not establish a universal quality
or cost improvement. Measure recall, task continuation, request count, elapsed
time and cost with the [evaluation guide](../guides/compaction-evaluation.md).

Defaults, limits and masking are configurable in global and model-scoped User
Settings. Protocol details live in [record generation](../contracts/record-generation.md),
[conversation context](../contracts/conversations.md) and
[session checkpoints](../contracts/sessions.md).
