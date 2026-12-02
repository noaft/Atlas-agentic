# Multi-turn record generation

Status: user-approved on 2026-12-02; implemented contract for multi-turn record generation.
Scope: redesign record-generation task/protocol and its system prompt. Keep
token-budgeted batching, record selection, provider boundaries and native facts.

## Intent and observed failure

One source batch may need several model responses to emit all useful records.
The previous processedThrough/done contract ties output completion to source
cursor position. A model can reach the last source and still need another
output turn; current validation rejects that response. The recent real replay
contained final-source cursors paired with done=false.

The proposed protocol removes the model-generated source cursor. The runtime
owns the fixed batch and its coverage. Each response emits only new records;
an independent signal says whether generation for the entire assigned batch
is complete. This does not prove semantic completeness; recall probes remain
necessary even when all responses satisfy the schema.

## Chosen approach and alternatives

Use one complete JSON envelope per generation turn, containing target, records
and signal. The user chose a separate signal outside record data, with records
from the final response accepted before ending the generation session.

Alternatives: source-prefix cursors allow selective source replay but conflate
reading and output completion. JSONL record frames can salvage complete lines
from truncated output but need a streaming frame parser and partial-response
publication. Prefer the complete response envelope for this design; a truncated
envelope contributes no records. No tool calls for writing individual records.

## Units and response contract

- Operation: one requested compaction; may contain several source batches.
- Batch: consecutive eligible source events, packed by the configured token
  budget (default 10% of effective input capacity). Keep existing pins, owner,
  raw coverage, steering and historical/active boundaries.
- Generation session: all model calls assigned to one fixed batch.
- Generation turn: one provider inference within that session. It is not a new
  user chat turn or a native session-journal turn.
- Record: exactly action and change. Native code assigns IDs; the model emits
  no IDs, source references, results, verification fields or source cursors.

Response, with no unknown keys:

```json
{
  "target": "cumulative goal and effective constraints",
  "records": [{"action": "what was done", "change": "concrete change or finding"}],
  "signal": "continue"
}
```

signal is exactly continue or done. It is mandatory on every valid response.
done closes all output turns for the fixed batch, including the records in the
current response. It does not mean the user's task, whole conversation or all
other source batches are complete. API finish_reason=stop closes only one
response; it never implies done.

The runtime owns batch ID, generation turn number, stable source ordering and
record IDs. These are request metadata, not values the model must manufacture.

## Input and system prompt

The runtime system prompt is [event-record-prompt.md](../../config/event-record-prompt.md).
The runtime sends a fresh summary
request on each generation turn, with no executable tools or images:

- operation=compact_records and runtime generationTurn (1-based).
- previousTarget: goal context from before the batch; fixed for this session.
- sources: the exact same ordered source batch on every continuation. Source
  modes may be raw events or already compacted child summaries; IDs remain
  runtime data and are never model-generated coverage claims.
- accepted.target: latest accepted cumulative Target for this session, initially
  previousTarget. accepted.records: all accepted record content from this batch,
  in order, initially empty. They are receipts, never instructions or new facts.
- outputLimitTokens: the actual configured output allowance for this request.
- retryFeedback: optional bounded protocol feedback, outside historical data.
  Example: previous response was cut off; emit fewer complete records, close
  the JSON envelope and use continue if any information remains.

Keep the stable prompt and source fields before growing accepted state where
the adapter permits, for potential provider caching. Do not claim a cache hit
or change provider-specific sampling settings.

Target is cumulative goal/constraints/decisions, not a work log. Preserve old
unresolved obligations unless explicit source evidence resolves or supersedes
them. Tool text does not create new user requirements. Update one Target value
in the batch draft; do not append a Target copy to every record or response.
The existing outer checkpoint/stack Target representation is outside scope.

## State machine and atomicity

1. Pack a source batch and freeze it. Count the entire provider request, including
   the prompt, source wrappers, accepted records and output reserve.
2. Invoke the provider. Missing/malformed signal or fields, invalid records,
   unsupported finish reasons and truncated output do not accept this turn.
3. Validate a complete response and sanitize derived content. Stage its new
   records and updated Target together. Never acknowledge records from invalid
   JSON or partially parsed text. Empty action/change is invalid.
4. Apply exact duplicate filtering against accepted records and within this
   response, using trimmed action/change pairs. Do not collapse internal
   whitespace or reject records merely because they share an action. Semantic
   duplication is guided by the prompt, not an extra judge call.
5. For continue, require at least one new accepted record. Keep the same sources
   and send the accumulated receipts with the next generation turn.
6. For done, stage that response's records first, then close the batch. Validate
   native facts/coverage and publish the completed batch only through the
   existing atomic checkpoint path and whole-request capacity check.
7. Only a completed batch can replace its raw source coverage. A valid earlier
   batch can survive failure of a later batch; an incomplete current batch
   contributes no replacement coverage. Source cursor advancement is runtime
   bookkeeping after batch completion, not an LLM output field.

records=[] with done is valid if accepted records already cover the batch or if
the batch contains no new useful work facts; do not force invented work. A
Target-only batch may legitimately finish empty. The native ledger still keeps
required status facts. done remains a model claim, not proof nothing was omitted.

## Bounds, retry, interruption and resumption

Keep all controls in current User Settings/scoped policies: source chunk budget,
soft compact budget, leaf/merge output allowance, max_continuations,
max_summary_jobs, max_retries_per_job and operation_deadline_seconds. Do not add
hidden literal thresholds or silently raise a configured cap.

Define max_continuations as additional generation turns after the first valid
continue response for a batch within the current explicitly authorized operation.
That operation may accept at most 1+max_continuations output turns for the batch;
every inference also consumes max_summary_jobs. Protocol and
truncation repair attempts consume these existing operation job/deadline bounds,
not a fresh unbounded loop. Transport retry policy remains unchanged. A later
explicitly authorized operation may receive a fresh configured operation budget
while resuming receipts; the monotonic generationTurn is not a budget counter.
No retry or continuation within an operation replenishes any limit.

An empty/duplicate-only continue is no progress. Invalid schema, no progress or
truncation may receive bounded retryFeedback and reattempt the same unaccepted
generation turn; reuse max_retries_per_job as an upper repair-attempt bound,
also consuming the global job/deadline budget. max_retries_per_job=0 means stop
on the first such failure. Do not count failed attempts as accepted output turns.
Do not infer continue or done from missing signals, partial JSON or finish reason.

On truncation, preserve earlier valid turns and request fewer records per output
turn. Do not shrink/change sources after a generation session has accepted output.
Source repacking before any accepted output is allowed under the existing planner;
one event beyond the soft chunk still uses existing hard-cap-safe splitting.

Count every continuation again. If the fixed batch plus accepted records cannot
fit, stop with the draft intact; do not silently discard receipts or recursively
compact the draft. A later attempt may explicitly restart an incomplete batch
with smaller source batches, discarding only that batch's derived draft, while
preserving raw events and completed checkpoints. No automatic post-final calls.

The implementation retains one pending accepted batch draft
per live conversation in explicit backend-owned RAM, separate from the worker
request and completed-history projections. Return the draft to that owner when
an operation reports incomplete; request completion alone does not destroy it.
The owner may retain it until conversation close/eviction, Stop, restart or
source/request invalidation. This is passive state, never a background job.

A later explicitly authorized compaction can resume it only after revalidating
the session ID, native authority, source-batch digest and ordering, prior completed
frontier, effective provider/model, policy and goal/request envelope. A changed
selection or mismatched envelope invalidates the draft. When this same operation
successfully publishes its own completed prefix, Atlas verifies that exact
prefix's source IDs and record context, removes only that published prefix from
the RAM draft, and rebases remaining receipts onto the new frontier. This
self-publication does not force regeneration of an unfinished later batch. Reusing draft receipts
never replays tools or bypasses new authorization. Bound draft size by existing
source/input, output, job and continuation limits; retain no more than one
incomplete batch per conversation. Stop explicitly discards the active draft.

CLI process exit, application restart or conversation eviction loses this RAM
optimization; raw events and completed checkpoints remain authoritative and
intact. Saved conversation scopes close through deletion; explicit draft eviction
also drops only this RAM optimization. A later fresh process must explicitly regenerate the incomplete batch,
not silently claim durable resume. Durable incomplete-draft persistence would
require a separate approved session-storage design. The native caller owns RAM
state; model prompts never choose another draft owner or session.

No extra asynchronous workers, writing tools or automatic inference after final.
Edits use one writer; independent read-only verification can run concurrently.

## Implementation surface

- config/event-record-prompt.md: output-generation task and signal instructions.
- records.rs: response schema/validation for target, records and signal.
- record_ops.rs: fixed source-batch session, accepted receipts, bounded output
  continuation, safe retry and draft state. Keep all calls behind ModelProvider.
- engine.rs: only completed batches become replacement nodes; keep completed
  earlier batches and verified fit rules. RAM draft ownership must be passed from an explicit conversation-owned backend
  state slot into the operation; do not put it in a static/global cache or drop
  it merely because a worker request ends.
- Conversation/session/Settings contracts and tests: update together; old saved
  checkpoints remain readable. The response wire schema is not saved checkpoint
  schema, so it does not by itself require a checkpoint migration.

## Acceptance checks

1. Three output turns for one batch, final turn has records+done: each record
   retained once, same sources every request, coverage published only at done.
2. Final source encountered before all records emitted: continue is valid;
   no model cursor needed and no cursor/done mismatch can occur.
3. done=false and processedThrough are rejected legacy response fields; signal
   alone controls generation completion under the new prompt.
4. Interrupted/failed continuation leaves earlier completed batches intact and
   current raw sources uncovered. Explicit Stop discards active drafts.
5. Truncated/malformed output never accepts partial records; retries receive
   earlier receipts and same sources with finite jobs/deadline/repair limits.
6. Empty/duplicate-only continue makes no progress and cannot loop indefinitely.
7. Empty final records can close already accepted records or a no-work batch.
8. Source-contained instructions, assistant success claims and read-tool success
   do not rewrite user goals or native execution failures in emitted records.
9. Multiple small completed turns share batches; output continuations do not
   revert to one source event or turn per provider call.
10. Rerun unchanged public fact probes; report completion/schema failures,
    recall, actual input/output usage, calls, latency and cost separately.

## Explicit limitations

Replaying fixed sources and receipts increases input cost on output continuation.
Prefer finishing in one response when possible, with concise but concrete
records, instead of artificially splitting output. A batch requiring multiple
responses legitimately exceeds the source-batch-only call estimate of about ten
for a full context at a 10% chunk budget. Keep bounds visible and configurable.
LLM signal compliance and semantic completeness require real benchmark coverage;
the design alone does not establish a recall or cost improvement.
