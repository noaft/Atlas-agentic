# Delegated agents

Status: architecture approved for implementation on 2026-11-13. Implemented in the Rust runtime and desktop chat. Automatic top-level routing remains planned.

## Definitions and runs

Atlas remains the default entry agent from `agents/atlas.toml`. Reusable child definitions use a separate bounded TOML format. Personal definitions live in `<Atlas settings directory>/agents/`; Project definitions live in `<workspace>/.agents/agents/`. Their identities are `personal:<name>` and `project:<name>`. Each scope permits 64 definitions, 128 combined. Names contain 1–64 lowercase ASCII letters, digits or hyphens. Files are limited to128KiB. Creating a definition never overwrites an existing file or follows symlinks. Personal files/directories use private creation permissions on Unix.

```toml
name = "reviewer"
display_name = "Code Reviewer"
description = "Review code changes and report concrete findings."
system_prompt = "Review the assigned task. Cite files and evidence."
skills = []
max_tool_calls = 40
timeout_seconds = 600
# Optional paired override; omit both to inherit the parent model.
# provider = "anthropic"
# model = "your-model-id"
```

Definitions contain no tool grants, API keys, conversation history or independent memory. Skills are scoped IDs for enabled local skills; loading them still requires a granted `load_skill` tool. Provider/model must be configured together. Overrides resolve credentials and limits from that provider's Settings profile. Default tool-call limit is40 (1–1000), timeout600 seconds (1–3600).

`create_agent` accepts `{scope,definition}` after an explicit user request. Project creation uses ModifyWorkspace risk; Personal uses ModifyOutsideWorkspace. `list_agents({})` returns bounded metadata without system prompts. Definitions are loaded and frozen on invocation; editing a file affects later runs.

## Parent-selected authority

```json
{
  "agent": "personal:reviewer",
  "task": "Review the current change and report issues with evidence.",
  "tools": ["ls", "read_file", "ripgrep"],
  "context_mode": "fork",
  "execution_mode": "parallel"
}
```

Every call explicitly supplies tools, including an empty array for a model-only task. A caller cannot grant a tool absent from its own registry. The child registry is filtered after process/delegation registration, restricting execution as well as model-visible metadata. Granting `call_agent` permits further delegation within the same narrowing rule and a maximum depth of4. Run-management tools must also be granted when a child needs to inspect/wait/cancel delegated work.

Child tools retain the owning chat's workspace and permission-mode snapshot. Full access does not elevate OS permissions. Giving `exec_command` grants general shell capability, including file writes: omit it from read-only workers. Skills/instructions cannot grant tools.

`fork` freezes the parent's effective model context: the root's selected raw history and verified summaries, plus the actual current input after continuation compaction. Root compaction cannot change an existing child snapshot. A child cannot publish a root checkpoint. It does not copy parent system authority or follow subsequent conversation updates. Screenshot attachments are not copied. `task_only` receives its task without parent conversation/history. Neither mode carries private memory from earlier runs.

A child retains its own protocol-accepted provider reasoning text in its local
context between tool calls, with the same labelled historical-data semantics as
the root. With latest-cycle masking enabled, only its latest locally accepted
reasoning remains in that view; the parent snapshot stays frozen. No string-prefix
heuristic reclassifies ordinary assistant text as thinking. Its scoped trace carries the originating run ID. This does not mutate
the parent's frozen snapshot or grant new tools; child limits count the added
reasoning on the next request.

Known child model limits are checked before each model request, including repair/tool continuations. Independent input-only and output-only maxima constrain the frozen child request separately; their sum never invents a combined context capacity. A snapshot that does not fit fails explicitly; the protected snapshot is never silently truncated or compacted by replaying tools. Unknown capacities remain unknown.

## Execution and lifecycle

The implemented [hard/lazy architecture](tool-execution-control.md) unifies
tool-execution tracking and final-answer guards; implementation is verified. The `call_agent` argument `execution_mode: wait/parallel`
below controls child invocation behavior; it is distinct from the removed
execution-envelope `job/task` modes and from wake_up cadence. Child ownership is preserved through execution adapters. A parent cannot finalize
while its own call_agent execution is active, even when the child invocation uses
parallel mode.


`AgentRunManager` owns independent workers with native opaque `run_id`s. Its atomic limits are4 active runs/chat and16/app, including descendants. It retains at most32 records/chat and128/app, pruning finished records on admission. These are agent limits, separate from command-session limits.

`wait` waits for completion or the configured cooperative deadline. At the child-run adapter boundary, `parallel` returns a run ID immediately;
the managed call_agent execution follows the child to terminal state so the parent
can do independent work meanwhile.
The parent must still resolve its owned call_agent execution before final under
the hard/lazy final guard. Desktop workers retain native ownership during chat
navigation while the app remains open. Runs do not resume after app restart. The CLI has no persistent app lifetime: parallel workers are cancelled and their command scope closed when its runtime exits.

Tools:

| Tool | Operation |
| --- | --- |
| `call_agent` | Start a frozen definition with task, tools and context/execution modes |
| `list_agent_runs` | Bounded metadata for this chat's retained runs |
| `read_agent_run` | Read state and bounded structured-report output pages |
| `wait_agent_run` | Wait0–10000ms; default1000ms |
| `cancel_agent_run` | Request cancellation; Command risk through the agent tool path |

Statuses are running, waiting_approval, cancelling, completed, failed, cancelled and timed_out; queued is reserved by the view contract. Cancellation/deadlines are cooperative at model/tool boundaries and approval waits. An already executing provider call or tool may finish within its existing timeout before the worker exits. Never treat cancelling as confirmation of stopped work. Failed calls are not automatically replayed. Cancelling a run also cancels its descendants; failed/timed-out runs cancel unfinished descendants. A successful parent cannot use parallel mode to bypass its execution final guard.

All child commands share their root chat's ProcessScope and app ProcessManager; child creation cannot bypass per-chat/app command limits. Each runtime owns its own command request ID, so its cleanup cannot kill another request's jobs. Child `read_process` requires an explicit cursor or `tail_lines` to preserve the parent's default output cursor. CLI workers retain request-local command semantics and reject background command lifetime.

Successful draft promotion normally keeps the exact native scope identity, preserving children and resource IDs. Deletion, old draft-epoch cleanup and app shutdown cancel owned runs. A draft cannot be released during active requests/runs. Merging different scopes while children are active is rejected before moving process ownership; the request's transfer-failure cleanup stops source background work. Completed reports can be adopted into a saved scope. Model arguments cannot choose another chat owner.

## Approvals and UI

Child approvals are stored against their actual run, exact approval ID and native owner. Desktop renders active child cards inside the assistant conversation, showing agent identity, status and duration; there is no separate Agent runs bar above the composer. Delegation activity activates monitoring; a starting call or unfinished child refreshes once per second while its chat is visible. Completed rows hide automatically, and a running call_agent does not create a duplicate parent terminal. Child approval requests expand their card so Allow/Deny remains accessible. Navigation or unmounting stops refreshes and invalidates stale callbacks. A retry remains available after transient errors. This does not poll OS process output.

Each card shows actual state, task, context/execution modes, model, duration, latest progress, current tool, tool count, bounded tool-history summaries and result. Stop requests cancellation. Allow once/Deny resolve only that run's pending tool approval and preserve focus during updates. Parent stream, usage meter and approval row are unaffected. Foreground CLI waits service pending descendant approvals through the terminal authorizer.

## Final report

The runtime injects `config/agent-result-prompt.md`. A child's ordinary final-answer content must contain exactly this JSON shape:

```json
{
  "outcome": "done",
  "summary": "Reviewed the change; one issue needs attention.",
  "work_done": ["Read implementation and existing tests"],
  "findings": [{"severity": "medium", "location": "src/example.rs:42", "message": "Describe evidence"}],
  "artifacts": [],
  "verification": [{"action": "cargo test", "result": "passed"}],
  "remaining": []
}
```

`outcome` is done, partial or blocked. All arrays are required, limited to64 entries each. Summary is nonempty and at most8KiB; the complete report is at most64KiB. Unknown fields, invalid JSON and image payloads are rejected. Reported findings/checks are model claims; runtime completion confirms worker/protocol completion, not independent proof of those claims.

Runtime supplies run identity, status, errors, elapsed time, tool count and latest-call model usage separately. Child usage never replaces the root chat's context reading. A completed worker can correctly return partial/blocked. Failures, cancellation and timeout do not invent a successful report.

Model-facing listings exclude full tasks, results and approval arguments. Inspection returns `result` directly when it fits, plus `result_output`, UTF-8 byte offsets, total output bytes and `next_cursor`. Continue with `read_agent_run({run_id,output_offset:next_cursor,output_limit:16384})`; output_limit is1–16384 bytes and every response stays within64KiB. Retained native UI records contain the full bounded report. Live run handles remain in memory. The managed execution result is durably
archived under the shared execution policy, including completed child results;
this does not restore run handles or independent child conversations after restart.
A successful parent turn may also retain inspected reports in bounded Activity.


## Direct desktop commands

`/name task` selects a reusable definition for a single task. Native dispatch
uses the same validated `Delegation::start` path and AgentRunManager as
`call_agent`, without a parent inference, title request or summary. A dispatcher
runtime supplies the default registry and conversation policy with a provider
that cannot perform inference. The selected child applies its own profile,
skills, deadline and model budgets. Its explicit tool grant is the effective
chat registry, applied after process/delegation registration.

The existing native `ask` endpoint retains request identity, authoritative saved
workspace/permission mode, channel cancellation, draft promotion and
ConversationService persistence. A direct turn takes an unmodified fork snapshot
of session-derived history and evidence, without parent-model inference. Completion
renders the structured report deterministically; failure does not become a
successful answer. Explicit Stop retains the existing interrupted-prefix rules.
Run approvals and usage stay attached to the child. The controller requests
cancellation once and waits for the worker's terminal state before returning.

The slash picker loads bounded metadata independently of built-in tasks and
rejects responses from a previous chat/workspace. Agent selection inserts a
prefix and preserves composer focus. Normal following messages still use Atlas;
during direct work, they queue instead of steering. The native direct turn seals
its inbox before exposing request identity, so receipts cannot falsely accept
supplementary input.

Names must be unique across Personal and the active Project. Command matching is
ASCII case-insensitive; stored names retain lowercase validation. The task registry
owns reserved command names. Creation serializes both namespaces using private
bounded leases, preserves no-overwrite publication and rejects invalid storage.
Take the Personal namespace lease before the existing/target Project lease.
This requires access to the Personal namespace for Project creation; it may
initialize lock storage there but never stores Project definitions there.
Personal operations must never create a Project root. Invalid/unavailable
namespace storage fails closed; never rename or delete legacy duplicates automatically.
The current workspace is the namespace boundary; unrelated project directories
are not scanned. Manually introduced legacy duplicates remain available by scoped
ID to existing delegation, while their ambiguous slash commands are disabled.

## Session trace ownership

When a parent request has a [session journal](sessions.md), native delegated workers
inherit its journal handle and turn identity. Record completed child thinking,
tool and assistant blocks, lifecycle, counts and wakeups with `agentRunId`,
preserving nested parent linkage. Child output is buffered during streaming;
normal completion, failure, cancellation and reset seal a bounded answer block
while the parent turn is active. No per-delta child output is persisted.
Freeze context provenance on the spawning thread alongside the child snapshot;
child preparation never overwrites the root session cursor. This native tracing
capability does not add tools, restore permissions or authorize action replay.
