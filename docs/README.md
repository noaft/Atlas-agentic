# Atlas documentation

Use the [README](../README.md) to start Atlas, [AGENTS.md](../AGENTS.md) for
contributor instructions, and [RULE.md](../RULE.md) for coding rules.

## Architecture

Start with the [architecture overview](architecture/README.md). These pages
explain the implemented system through behavior, reasons, benefits and tradeoffs;
they do not mirror the source tree.

| Document | Question |
| --- | --- |
| [Events and storage](architecture/events.md) | Why one ordered session journal supplies several views |
| [Tool management](architecture/tools.md) | How owned executions, evidence, wakeups and cancellation fit together |
| [Live chat](architecture/live-chat.md) | How queueing, steering and Stop preserve control during work |
| [Compaction](architecture/compaction.md) | How thinking masking, Target/records and checkpoints manage context |

## Guides

| Document | Purpose |
| --- | --- |
| [Atlas reference](guides/reference.md) | User configuration, features, storage and logs |
| [Development](guides/development.md) | Toolchains, CI, verification and test isolation |
| [Compaction evaluation](guides/compaction-evaluation.md) | Manual cost-bounded recall replay and coding continuations |
| [Process demo](guides/process-manager-demo.md) | No-key demo and desktop walkthrough |
| [Windows releases](guides/windows-release.md) | Tags, packaging, checksums and publication |
| [UniKey on WSLg](platforms/wslg-unikey.md) | Reproduction notes and verified workaround |

## Implementation contracts

These references own exact behavior, schemas, defaults and constraints. Read the
relevant contract before changing a subsystem. A provider or Settings detail
belongs here without needing a separate architecture chapter.

| Document | Scope |
| --- | --- |
| [Executions and wakeups](contracts/wakeup.md) | Execution protocol, scheduler, results and recovery |
| [Process sessions](contracts/process-sessions.md) | Commands, quotas, cursors, ownership and OS cleanup |
| [File and computer tools](contracts/file-and-computer-tools.md) | Workspace helpers, search, input, capture and permissions |
| [MCP](contracts/mcp.md) | Configuration, transports, OAuth and connection cleanup |
| [Skills](contracts/skills.md) | Storage, imports, request snapshots and Settings |
| [Delegated agents](contracts/delegated-agents.md) | Definitions, grants, runs, reports and slash dispatch |
| [Model providers](contracts/model-providers.md) | Adapters, profiles, discovery, limits, retries and usage |
| [Record generation](contracts/record-generation.md) | Source turns, outbound batches, signals, reconciliation and drafts |
| [Conversations](contracts/conversations.md) | History selection, compact context, progress and repair |
| [Sessions and logs](contracts/sessions.md) | Persistence, event identity, checkpoints, cursors and diagnostics |
| [Desktop state](contracts/desktop-state.md) | Session/workspace ownership, tasks, UI and IME |
| [Live chat input](contracts/live-chat-input.md) | Queueing, accepted input, inference interruption and Stop |

## Decision history

The [decision index](decisions/README.md) preserves approved designs and earlier
rationale. Dates and status distinguish implemented behavior from historical or
superseded proposals. The current contracts remain authoritative for defaults
and protocol details. [VISION.md](../VISION.md) separates the current foundation
from planned routing.

## Drafts and approval workflow

Keep architecture explanations, implementation references and explicitly approved
designs under `docs/`. Describe implemented behavior as implemented; distinguish
it from future proposals. Writing a design does not approve it.

Superpowers drafts, plans, ledgers, research scratch, previews, screenshots and
test logs belong under Git-ignored `.superpowers/`. This overrides skill defaults
that would write to `docs/superpowers/`. That old location and local `.worktrees/`
are also ignored. Never force-add workflow artifacts or ignore runtime skills and
agent definitions as scratch.

When the user explicitly approves a design, promote a curated copy from
`.superpowers/specs/` to `docs/decisions/` or the relevant docs section. Record
approval and implementation status, link it from this index and update the owning
contract when behavior changes. Keep plans and logs out of that promotion.
Pending drafts stay local until approved. Older workflow documents remain local
under `.superpowers/archive/2026-11-09-docs/` and in Git history; their presence
does not establish approval.
