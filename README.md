# Atlas Agentic

A desktop-first AI assistant for chat, files, shell commands, computer control,
and coding. The Tauri desktop app and Rust CLI share a Rust runtime and local
conversation history.

**Status:** Atlas supports reusable child agents with parent-selected tools. Automatic routing is planned.

## Run the desktop app

Install Rust (rustup), Node.js/npm, and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).
Use the versions in [rust-toolchain.toml](rust-toolchain.toml) and
[.node-version](.node-version) to match CI. On Debian/Ubuntu, also install:

```bash
sudo apt install libxcb1 libxrandr2 libdbus-1-3 libdbus-1-dev pkg-config
```

From the repository root:

```bash
npm ci --prefix desktop
npm --prefix desktop run tauri dev
```

Open **Settings → Models & providers**, choose a provider, add its API key, and
select or enter a model ID. New chats start in an automatically created `Atlas`
folder in your home directory; you can choose another folder per chat.

Model capacity fields show limits reported for the selected model and endpoint
when available, or `Unknown` when the provider does not report them. Viewing these
values does not save custom overrides. Explicit overrides take precedence;
editing one reported limit keeps its reported companion value. The default
output budget remains separate from model capacity.

## Windows release builds

Push a stable version tag such as `v0.1.0` to build a Windows x64 `.exe` installer
and publish it with a SHA-256 checksum to GitHub Releases. The tag must match the
app manifests and lock files; GitHub Actions runs tests before packaging and
publishing. Ordinary pushes, merges and PRs run CI checks without building or
uploading desktop app binaries. See the
[Windows release guide](docs/guides/windows-release.md) for version updates,
commands, and troubleshooting.

## Features

- **Chat:** streaming replies, independent conversations, local history and Activity.
  Messages sent while Atlas waits for tools join the active turn. During inference,
  they queue above the input and join the active turn at the next model pause.
  **Steer** interrupts generation to apply a selected message sooner.
  Send and Stop share one button: an empty input shows Stop while Atlas is working.
  **Stop** retains the displayed partial answer and pauses the queue; remove queued
  messages or select Resume when ready. Queues are not restored after reload.
  See [Live chat input and Stop](docs/architecture/live-chat.md).
- **Models:** DeepSeek, OpenAI, Anthropic, Gemini, and OpenAI-compatible endpoints.
- **Files and coding:** search, read by line range, paginate directory listings,
  create, patch, move, copy, and delete files.
- **Commands:** run shell commands, inspect output, and manage per-chat background
  processes on desktop. Inspect the last N log lines and their positions.
  Active tools appear inline as terminal cards.
- **Computer control:** open applications, capture the screen, and use mouse/keyboard.
- **Skills:** Personal and Project libraries; import from GitHub, folders, or files;
  preview, edit, search, and enable/disable skills.
- **MCP:** local stdio and remote HTTP servers, OAuth sign-in, and explicit tool checks.
- **Agents:** reusable Personal/Project definitions, fork or task-only runs, parallel
  delegation, scoped approvals, and inline run/results inspection. Use `/name task`
  to address a saved agent directly for one turn; the next ordinary message uses Atlas.
- **Context:** token-usage display and context computed from the complete session,
  including interrupted work and tool failures. Compaction is currently disabled.
- **Recovery:** transient model failures retry up to five times; unfinished work
  is retained after a valid response, and continuation waits for your next message.

## CLI

Set a provider API key in your environment or a local `.env` file
(see [.env.example](.env.example)):

```bash
export DEEPSEEK_API_KEY="your_api_key_here"
cargo run -- ask "hello atlas"
```

Replies stream by default. Each request starts a new conversation; use the ID
printed after a reply to continue it:

```bash
cargo run -- ask --conversation <id> "continue"
cargo run -- conversation list
cargo run -- help
```

Help works without an API key. The CLI starts in your current directory.

## Permissions and storage

| Mode | Allowed without confirmation |
| --- | --- |
| Ask | Ordinary workspace reads |
| Workspace | Reads and non-destructive structured workspace changes |
| Full access | All registered tools within your OS-user permissions |

Set concurrent-command limits per chat and across the app in **Settings → Permissions**.

The starting folder is not a shell sandbox. Commands can access other paths with
normal OS permissions. Desktop observation/control requires approval in Ask and
Workspace modes. Screenshots stay in memory for the turn and may be sent to your
model provider.

Each chat is stored in one dated session JSON; history and Activity are computed
from it. Initial sends that never obtain a valid reply are not saved.
History stays local. Saved model API keys are plaintext in a private user-local
settings file; MCP OAuth credentials use the OS credential store.

## Development

```bash
cargo fmt --check
cargo test
npm --prefix desktop test
npm audit --prefix desktop --audit-level=high
npm --prefix desktop run build
```

## Documentation

- [Architecture](docs/architecture/README.md): event storage, tool management,
  live chat and compaction, with reasons and tradeoffs.

- [Detailed reference](docs/guides/reference.md): provider configuration, tools,
  Skills, MCP, memory, storage paths, and logs.
- [Delegated agents](docs/contracts/delegated-agents.md): definitions, tools, runs and reports.
- [Process demo](docs/guides/process-manager-demo.md): try command sessions without
  provider credentials.
- [Documentation index](docs/README.md), including the Vietnamese input fix for WSLg.
- [Repository guide](AGENTS.md) · [Coding rules](RULE.md) · [Product vision](VISION.md).


For a no-key tool-execution demo, run `cargo run --example wakeup`. See the
[Wakeup protocol](docs/contracts/wakeup.md) for scheduling and durable results,
and [direct agent commands](docs/contracts/delegated-agents.md#direct-desktop-commands)
for `/name task` behavior and naming rules.
