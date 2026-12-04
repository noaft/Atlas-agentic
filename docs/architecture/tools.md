# Tool management

Every tool invocation is an owned execution, including a fast file read. The
model asks for an action; the runtime validates and authorizes it; a resource
manager owns the work and its outcome.

## Why one execution path

Without a shared path, fast tools, commands, MCP calls and child agents can each
acquire different rules for permissions, cancellation and result storage. That
makes failures difficult to interpret and cleanup easy to miss.

Atlas separates shared execution control from the resource that does the work.
A file helper does not become an OS process merely because both have an execution
record. Commands still need process containment; child agents still need grants;
MCP connections still have their own transport lifetime.

```mermaid
flowchart TD
    Request[Agent requests a tool] --> Gate[Validate arguments and native authority]
    Gate --> Approval[Apply permission and approval policy]
    Approval --> Execution[Admit one owned execution]
    Execution --> Local[Local tool worker]
    Execution --> Process[Managed process]
    Execution --> Remote[MCP request]
    Execution --> Child[Delegated agent]
    Local --> Result[State and bounded durable evidence]
    Process --> Result
    Remote --> Result
    Child --> Result
    Result --> Notify[Owner notification]
    Notify --> Continue[Inspect evidence and continue]
```

Ownership comes from the native chat and agent scope. An opaque execution ID
identifies work; possessing the ID is not authorization to control another chat.
Skills can supply instructions, but cannot grant tools or expand permissions.

## Separate work from waiting for it

Long-running work should not hold the conversation hostage. An agent can wait
for a notification or make progress on independent work while a tool runs.
Each agent has one consumer for its live turn updates; independent owners and
tool workers can run concurrently. State changes are serialized in short critical sections; tool work,
network I/O and model calls do not run while holding those shared locks.

Hard and lazy wakeups select reminder cadence. Both notify on completion, error
or required interaction. Cadence does not change permissions, timeouts or the
execution's lifetime. Changing a wakeup schedule does not invoke the tool again.

Notifications describe state rather than dumping logs into context. The agent
selects bounded evidence when needed. Output cursors let separate readers inspect
results without consuming each other's view. If retention limits removed output,
the read reports that loss instead of pretending the result is complete.

This reduces idle polling and repeated output in model requests. It also makes
inspection an explicit responsibility: a completion notification alone does not
justify claiming that a test passed or a command succeeded.

## Retry publication, not the action

An execution records its result before announcing a durable terminal revision.
If storage publication fails, recovery can retry saving the result. It must not
rerun the action to reconstruct missing evidence.

Likewise, a failed model request, malformed reply, changed instruction or
compaction failure does not replay completed tools. External side effects may
have uncertain outcomes, so execution identity and preserved evidence matter
more than assuming an action can safely be tried again.

## Cancellation and completion are different

Stop requests cancellation. Atlas remains in Stopping or Cancelling until the
worker exits; a tool can finish before it observes the request. Process groups
and platform-specific containment help clean up descendants, but cannot undo a
file write or external action that already happened.

A final answer is blocked while required work is running, cancelling or has
unhandled terminal notifications. The agent must inspect enough evidence to
support its conclusion. Failure can still end in an honest report of unfinished
work; the guard does not force retries until success.

Only explicitly requested background services can outlive a final answer, under
their own ownership and limits. Lazy wakeups do not grant that lifetime. There
are no automatic model calls after final or restart.

The benefit is consistent control across tool types without hiding their
resource differences. The tradeoff is more explicit state and evidence handling
than a simple synchronous function call.

Detailed contracts: [executions and wakeups](../contracts/wakeup.md),
[process sessions](../contracts/process-sessions.md),
[delegated agents](../contracts/delegated-agents.md).
