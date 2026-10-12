# Demi

A minimal Rust coding-agent project: a small durable kernel, first-class in-process agents, and replaceable interfaces. **Durable multi-agent foundation with an opt-in OpenAI adapter; not yet a coding agent.**

The destination is a delegation-first assistant with SQLite-backed searchable context and capability-scoped Wasmtime extensions for tools, providers, frontends, input, rendering, and skills. Ratatui is the first frontend, not the core architecture.

## Try the foundation

Requires Rust **1.96+** (tested on 1.96.1) and a C compiler (SQLite is bundled). The independent kernel still supports Rust 1.89.

```sh
cargo run --locked -- demo
cargo run --locked -- tui
```

These default commands need no credentials or network model calls. The scripted provider echoes input after a short delay; `ask: Which language?` demonstrates a durable user-input wait.

### Opt in to OpenAI

Set `OPENAI_API_KEY` through your environment/secret manager, then select an available Chat Completions model explicitly:

```sh
cargo run --locked -- --db .demi/openai.sqlite tui --provider openai --model MODEL
```

This sends bounded conversation context to OpenAI and may incur cost. Use a separate database to avoid sending existing scripted conversations: ready agents in the selected store are scheduled at startup. Keys are not accepted on the command line. The adapter has been tested against local HTTP/SSE fixtures, **not a live provider**. The host can execute four bounded agent-control operations; no filesystem, shell or network tools are exposed. Interrupted calls require explicit retry; billing may duplicate.

In the TUI:

- `/spawn worker Explain this repository` creates a child under the viewed agent.
- `/code TEXT` delegates one child before root model work; `/fanout N TEXT` explicitly requests a bounded sibling batch. These are task policies, not yet file-editing tools.
- **Tab / Shift+Tab / arrows** select an agent; `/root` returns to the main agent.
- Plain text sends to the viewed agent; `/steer TEXT` queues input for its next turn boundary.
- `/cancel` cancels the selected subtree; `/retry` explicitly retries interrupted work and may duplicate provider cost.
- **PageUp / PageDown** scroll; **End** follows new messages.
- `/quit` or **Ctrl+C** exits. The input editor currently supports append/backspace, not modal editing.

Data defaults to `.demi/context.sqlite`. Use `--db /path/to/context.sqlite` for a separate store. Close the TUI before using inspection commands: one Store owns a database at a time.

```sh
cargo run --locked -- agents
cargo run --locked -- transcript <agent-id>
cargo run --locked -- search <root-id> "literal phrase"
```

### Operator effect recovery

Close the TUI before using these commands; the database permits one Store at a time. Recover explicitly, then inspect unresolved effects globally or every invocation state for one agent. Inspection never performs recovery. `effects` emits JSON Lines with a maximum page size of 100; use the last `sequence` as the next `--after` cursor.

```sh
cargo run --locked -- recover
cargo run --locked -- effects --after 0 --limit 50
cargo run --locked -- effects --agent <agent-id> --after 0 --limit 50
cargo run --locked -- resolve-effect <invocation-id> <succeeded|failed|not-started> --evidence "non-secret operator evidence" --confirm
```

`recover` classifies interrupted work but never replays external effects. Reconciliation requires explicit `--confirm`; evidence is an operator assertion, not rollback or external verification. Never include credentials or secrets. Resolve ambiguous unsafe/reconcilable effects before retrying. `/retry` and retrying provider work can duplicate provider cost.

## What exists

- Transactional agent hierarchy, command deduplication, transcripts, mailboxes, event log, FTS5 search.
- Bounded in-process provider tasks, one turn per agent, and a reserved root slot.
- Frozen turn input, generation-fenced results, subtree cancellation, and explicit crash recovery.
- Invocation intent/start/outcome ledger, conservative unknown-effect handling and confirmed operator reconciliation.
- Opt-in bounded OpenAI streaming transport; model selection, usage, structured errors and tool-call identity survive restart.
- Schema-v4 host-authorized spawn/await/message/input controls, finite grants/quotas and immutable task/attempt outcomes.
- Durable child-completion notifications and user request/reply waits.
- Headless demo, inspection CLI, and interactive Ratatui frontend.

**Not yet:** filesystem/coding tools, production Wasmtime host, MCP, Helix input, package management, or a production security boundary. Awaited results wake parents exactly once; ordinary notifications do not. Interrupted requests require explicit retry; external effects will never be advertised as exactly-once.

## Build and verify

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
python3 scripts/smoke_tui.py  # Unix: real PTY, crash/restart, terminal restoration
```

## Continue building

Start at **[STATUS.md](STATUS.md)**. The [roadmap](docs/ROADMAP.md) contains **30 implementation tickets** from foundation → MVP → self-hosting → full extension surface. The Wasmtime/Rig gates, invocation ledger and provider adapter now pass. Confined Linux filesystem capabilities are also validated as an unexposed library. Authorized delegation is validated too; next is the read-only coding-tool set. Spike workspaces under `spikes/` have separate lockfiles; test them on Rust 1.96.1. Test kernel compatibility with `cargo +1.89.0 test -p demi-core --locked`.

- [Architecture](docs/ARCHITECTURE.md) · [ADRs](docs/decisions/README.md)
- [Security and trust model](docs/SECURITY.md)
- [Current core contract](docs/BOOTSTRAP-CONTRACT.md)
- [Pi extension requirements](docs/research/extension-requirements.md)
- [Contributor/agent instructions](AGENTS.md)

Development uses Jujutsu. Licensing and distribution terms remain an owner decision before public release.
