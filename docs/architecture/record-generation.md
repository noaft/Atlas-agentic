# Compaction source turns and outbound request batches

Status: implemented. Terminology corrected with the user on 2026-12-02.
The runtime prompt is [event-record-prompt.md](../../config/event-record-prompt.md).
Target reconciliation uses [event-target-reconcile-prompt.md](../../config/event-target-reconcile-prompt.md).

## Units and signals

A **source turn** is one fixed partition of consecutive eligible historical
events or child summaries. Its source budget defaults to 10% of effective input
capacity (`chunk_budget_percent`). Native conversation turns are historical
boundaries, not this unit: many small conversation turns can share a source turn.
Keep pins, owner boundaries, chronological coverage, steering and the boundary
between active and historical input.

An **outbound batch** groups requests for independent source turns. It is a
request scheduling mechanism; the model receives one source turn per request.
`request_batch_size` defaults to 3, is configurable from 1 through 128, and bounds
admitted requests per batch. Production adapters overlap interruptible HTTP on
one current-thread runtime. Default/custom adapters may execute sequentially
through the same per-request contract; no provider-specific offline Batch API
is assumed. A size of 1 retains sequential scheduling.

Each source turn can need several output requests. A response can explicitly
request continuation:

```json
{
  "target": "goal context supported by this source turn",
  "records": [{"action": "meaningful activity", "change": "concrete change or finding"}],
  "signal": "continue"
}
```

`target` and `records` are required. An omitted `signal` defaults to `done`: accept
the valid records and close the source turn without a repair call. When supplied,
signal must be `continue` or `done`; null and unknown values are invalid.
`continue` requeues another request for THIS source turn, with its unchanged sources and accumulated accepted records. `done` accepts
the final response's records before closing THAT turn. It says nothing about
other source turns, the outbound batch, the historical user's task or the whole
compaction operation. Truncated JSON, invalid records and output cut off by the
provider remain errors; provider `stop` alone cannot replace a valid response.
The model emits no IDs, source references or cursors.

For example:

```text
Source partitions: A, B, C
Outbound batch 1: A request1 -> done; B request1 -> continue; C request1 -> done
Outbound batch 2: B request2 -> done
Publication order: A records, B records (all pages), C records
```

A request contains runtime `sourceTurnId`, 1-based `requestIndex`, fixed ordered
`sources`, frozen `previousTarget`, its own `accepted.target` and
`accepted.records`, `outputLimitTokens`, and optional bounded `retryFeedback`.
Receipts never include runtime record IDs and never cross into another turn.
The request index advances only after a valid response; repair retries retain it.

## Ordered application and Target reconciliation

All admitted request results are correlated by native input position and applied
serially. A model cannot choose a destination turn or session. Process every
sibling outcome before acting on an error: A/C success is retained even when B
fails. Completed turns are never resent while another turn continues or retries.
No cache/journal mutex is held across inference; network concurrency is read-only
and native draft updates/checkpoint publication have one writer.

Independent turns cannot read each other's future Target updates. Their local
Targets are therefore reconciled in SOURCE order with the prior global Target
and genuine conversation evidence before a multi-turn prefix can publish.
Reconciliation is isolated no-tool inference under the same input/output,
job, retry and deadline limits. Its returned records do not add work records.
It must return a nonempty Target and signal done (or omit signal). Reserve an
existing job slot when independent Target reconciliation may be needed; do not increase the
configured total. Identical unchanged Targets or a valid sequential Target chain
can use a native fast path without additional inference.

Reconciliation folds source-ordered, provider-counted windows. Reports contain
local Target/record notes and only the already frozen user-message fragments,
never a reattached oversized original message. A report itself can be split at
UTF-8 boundaries if necessary. Each accepted window advances a RAM cursor and
updates the accumulated Target. If job/deadline limits run out, retain this
cursor and finish reconciliation on a later explicit operation before issuing
more source requests. Do not repeatedly resend accepted Target windows or
regenerate completed source turns. Original-item coverage still publishes only
after the whole necessary Target fold completes.

Never simply choose the last independently generated Target: a constraint in A
must survive when C changes something unrelated. Tool output/assistant proposals
do not create user requirements; later genuine user decisions may supersede
older conflicting requirements. The model's done/reconciliation claims do not
prove semantic completeness; recall and task benchmarks remain necessary.

## Bounded scheduling and draft ownership

Before dispatch, count each full provider payload including prompt, wrappers,
frozen source turn, accepted receipts and output reserve. Pack by provider
estimates, not event count. An event exceeding the soft source-turn budget may
stand alone if it fits the hard input cap. Hard-cap-safe splitting mutates only
an unplanned suffix, never an already frozen turn's sources or range.

Reserve each admitted request against `max_summary_jobs` before dispatch. Retries
also consume that shared allowance. `max_continuations` bounds additional valid
output pages PER SOURCE TURN within the current authorized operation; one slow
turn does not share another turn's continuation counter. `max_retries_per_job`
bounds schema/truncation/no-progress repairs, and transport retries also obey the
existing model retry policy. Operation deadline/cancellation covers all requests.
Queue remaining requests when a batch is full; never drop them to enforce size.
No internal loop replenishes job limits. A later explicitly authorized operation
may receive fresh configured limits while preserving receipts/request numbering.

Empty/duplicate-only continue is no progress. Deduplicate exact trimmed
action/change pairs within a turn without collapsing internal whitespace or
rejecting distinct changes for the same activity. Empty final records can close
previous receipts or a no-work/Target-only turn; do not invent work.

One conversation-owned RAM draft contains ordered source turns, including
completed siblings behind an unfinished turn. Only the longest contiguous done
prefix ending at an ORIGINAL source-item boundary can replace raw coverage.
If fragments of one original event are incomplete, no part of that original
item is falsely covered. A later completed C remains staged behind incomplete B.
Only validated reducing checkpoints whose entire request fits can publish.

Before reuse validate session, native authority, request/goal envelope, provider
source/model, source fingerprints/order, policy and prior frontier. Unknown
provider identities disable cross-operation reuse. When the SAME operation
publishes its verified prefix A, remove only A from the draft, rebase remaining
ranges/frontier key, and retain B's receipts and C's completed records/IDs. Keep
each retained turn's frozen sources and previousTarget unchanged; reconcile
later against the newly published global Target.

Stop, explicit eviction, deletion, incompatible state changes and restart
invalidate drafts. Passive RAM alone never starts model calls after final or
restart. Cache lease invalidation prevents an older worker restoring an evicted
draft. Raw events and completed checkpoints remain authoritative. Incomplete
drafts are not journal events, diagnostics, frontend payloads or durable history.

## Provider contract and cancellation

ModelProvider/Agent expose `summarize_batch_with_control`: one Result per input
request, in the same order, including errors. A malformed result count accepts
no sibling response. LocalAgent forwards to the configured provider. Native
adapters retain their own payload, authentication, response/usage parsing and
nonthinking summary behavior. No caller gains tools or changes provider sampling.

Production batched I/O polls the caller's cancellation predicate locally while
awaiting response headers/body chunks. It requires no Send/Sync change to the
caller or fake provider. All admitted futures complete/drop before the batch
returns; no detached inference worker outlives cancellation or final. Existing
120-second transport timeout, bounded JSON bodies, redirect/retry policy and
private credential handling remain in force.

Saved checkpoint schemas remain unchanged and readable. Older saved policies
without request_batch_size receive its bundled default; this setting changes
scheduling, not native pin reconstruction. Existing global/provider-model User
Settings expose source-turn budget, batch size, output, retry, continuation,
job/deadline and protection controls through one shared policy.

## Thinking masking during compaction

`mask_thinking_on_compact` defaults to true and is exposed in global/model User
Settings independently of `auto_enabled`. Ordinary requests retain thinking and
tool evidence. Only an admitted compaction removes older reasoning, retaining
the latest reasoning and its tool cycle per owner. Tools otherwise follow normal
record compaction and native pending/error/evidence protections.

Native checkpoint `maskedReasoningIds` persists the omission only after verified
publication. Source events and fingerprints remain unchanged. Record generation
receives source identity and omission metadata instead of discarded reasoning
text, preserving coverage, packing and batch scheduling. If native masking alone
reaches the request target, no generation is needed. New reasoning accumulates
until the next compact; disabling this option does not undo earlier checkpoints.
The previous saved field `mask_previous_cycles` is accepted as a legacy alias.
