# Evaluating compaction and coding continuations

`examples/context_eval/` is an explicit, manual evaluation harness. It does not
change Atlas settings or runtime defaults. Automated tests use local data only;
`cargo test` never opts into the paid run.

The harness uses the production compactor and the provider's real outbound batch
implementation. It loads `agent.toml` without compaction overrides, so the report
records the current production policy, including 12 summary jobs per operation,
120 seconds, two protected recent exchanges, and the configured repair/selection
limits. A later authorized request is a separate operation; a per-operation job
limit is not a whole-session request limit. Model input/output limits are explicit
benchmark settings, not capacities inferred from a model name.

## Offline verification

```bash
cargo test --example context_eval
cargo run --example context_eval -- --check-fixtures
```

The first command tests failed/missing-answer denominators, case path boundaries,
ledger corruption, whole-batch admission, durable reservations, expired-case
rejection before any API call, result aggregation and the coding
success gate without a provider. The second manually checks that each local
Python fixture fails before its fix and passes with a known-correct implementation;
it requires Python but no credentials or network. `--config PATH` can select a
copy of the example configuration with another Python command.

## Manual provider run

Read and edit `examples/context_eval/config.toml` before running. It contains the
priced model/endpoint, explicit planner limits, peak uncached token rates,
cumulative dollar/request caps, per-case chat limits, case deadline and fixed
local check command. The case clock is shared across compact, continuation and
probe provider requests; it is independent of the unchanged production
compaction deadline. Local check commands have their own five-second bound. `agent.toml`, `probe-prompt.txt` and `continue-prompt.txt` contain
the prompts and tool/repair limits. Price changes require updating the configured
rates; API token usage estimates a conservative cost, not a provider invoice.
The native summary jobs retain their production thinking policy.

The example accepts a frozen `cases.json` with the same schema as the local
public-trajectory replay: each case has an alphanumeric/underscore/hyphen `id`,
`problem`, ordered `turns` containing `assistant`, `action` and `observation`, and
`questions` mapping IDs to `question`, `expected` and `match: exact | contains`.
Expected answers are used only by the scorer, never supplied to the model.
The cases file SHA-256 is included in the report. Public source information and
question revisions belong in the accompanying dataset manifest/protocol.

For example, using an existing locally prepared public replay:

```bash
cargo run --example context_eval -- \
  --live \
  --env .env \
  --cases .superpowers/benchmarks/public-comparison/records-33b6d08/cases.json \
  --output .superpowers/benchmarks/context-eval-new-run \
  --ledger .superpowers/benchmarks/compact-pilot/run-20261201/cost-ledger.json
```

The output directory must be new. Use `--replay-only` or `--continuation-only` to
run one part. This is a manual opt-in: `--live` is required before reading
credentials or calling the model. The env file is parsed without exporting its
credentials to check-command child processes. An existing environment model or
endpoint must match the explicitly priced configuration. Do not put tokens in
arguments, reports, prompts or tracked files.

The ledger is exclusively locked for the run and privately/atomically replaced.
The replacement file is synced before publication; Unix also syncs the parent
directory before an admitted batch can dispatch.
The entire admitted outbound batch is reserved durably before dispatch. On crash
or missing usage, unresolved reservations retain their projected charges rather
than resetting spend to zero. Reservations and retries count against the shared
cumulative request cap. Reusing a prior ledger preserves its spend; a missing
ledger starts a new independently scoped budget, not the previous budget's
balance. Reports contain numeric usage and protocol shape, not raw provider
reasoning or responses; native private sessions retain their ordinary history.

## What the two evaluations measure

### Frozen public replay

No historical action is executed. Each tool observation is imported as a read of
historical evidence, which does not establish that the recorded command passed.
Available historical assistant reasoning text becomes `model_reasoning`, without
inventing missing traces. The report includes its byte/event counts; sparse
reasoning cannot establish a benefit from reasoning retention.

The normal manual compaction operation runs once. If it cannot fit the protected
request, that case scores zero and stays in the total denominator; it is not
silently dropped, retried with a larger budget, or probed on raw history. A valid
compacted request is followed by one fixed question probe. Record/probe counts,
input/output tokens, elapsed time, protocol signals and checkpoint fit/target
state are reported separately. Missing signal responses are counted, not assumed
to be evidence of semantic completeness.

### Local coding continuation

Two small Python tasks run with fresh, separate data/workspace directories in
`raw` and `compacted` arms. Both start from the same task, broken code, an actual
failed check, scripted prior reasoning, a completed schema/initialization step,
and irrelevant historical reads. The compacted arm performs one explicit deep
compaction before continuing; a compact failure fails the arm. Both then use the
same production reasoning retention and actual model/tool loop. This comparison
measures continuation after compaction, **not** an ablation of thinking retention.
New returned reasoning bytes are measured; prior plans are labelled as scripted
fixtures, not claimed to be traces produced by the measured model.

The model receives actual workspace read/patch tools, a fixed `run_checks`
command tool, and an initialization sentinel that refuses and counts attempts to
repeat the seeded completed step. No arbitrary shell tool is exposed. The fixed
checker uses Atlas's bounded command runner, a five-second timeout and bounded
output. The evaluator independently reruns the checker after the agent finishes.
A pass requires all of the following:

- The agent completed without a runtime error or Stop.
- The agent itself ran checks and the independent check passes.
- The checker and completed artifact remain byte-identical.
- The completed initialization was not requested again.

The initialization sentinel detects an attempted repeat; it intentionally does
not replay the side effect. It is not a general detector of every redundant
read, edit or check. A protected-checker modification is a failed arm even if its
rewritten checker exits successfully.

Python executes candidate code with the OS user's permissions; this harness is
not a security sandbox. Use a disposable development environment for live coding
runs. Fixtures, files, private sessions, per-case results and the final report
stay under the chosen ignored output directory for inspection.

## Interpreting results

Report recall, executable check results, attempted repeated initialization,
latency, actual provider usage, configured rate estimates, missing signals and
budget/fit state independently. Do not combine recall questions with task passes
into a single percentage. Raw-context success does not prove that compacted
context preserves all constraints. A single run on three trajectories and two
small coding tasks is a pilot, not SWE-bench solve rate, statistical significance
or evidence that one model/strategy is universally better.

Earlier replay pilots used 128 jobs, zero repairs, ten protected exchanges and a
300-second deadline. The production-default pilot changes several settings and
reasoning representation together. Direct score/time differences cannot be
attributed only to the 12-job cap or to thinking. Compare repeated, matched-policy
runs before tuning defaults or adding masking.
