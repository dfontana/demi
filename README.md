# Demi

Demi is a local-first Rust agent project with a durable, provider-neutral core and a Ratatui interface. **The current executable is a scripted foundation with an opt-in OpenAI adapter and explicit, bounded native-tool paths. A different conversation-first product direction has been accepted, but is not implemented.** This is not yet the redesigned coding workflow or a production security boundary.

## What works today

- The default `tui` (and legacy `demo`) use a deterministic scripted provider. They need no API credentials and make no model-network calls.
- OpenAI is an explicit provider opt-in. It sends conversation context to OpenAI and may incur cost. The adapter uses `OPENAI_API_KEY` from the launch environment; keys are not command-line arguments.
- Filesystem and process features are off by default. Current Linux native paths use explicit workspace registration/grants; Write and Process also have separate review/dispatch steps. Agents and their workers are durable records and in-process tasks, **not agent subprocesses**.
- When the OpenAI-backed TUI starts, it schedules **all Ready agents in the selected database**, not only the currently visible agent. Existing Ready work may therefore make network calls and incur cost. Use a separate database if you do not want to send existing conversations. The accepted paused-on-reopen behavior is not implemented yet.

For current CLI commands, workspace registration/grants, review/dispatch steps, and library workflows, see the [current-implementation legacy guide](docs/LEGACY-CLI.md). That guide describes the existing interface; it does not imply that the redesign has landed.

## Run, build, and test offline

The application and adapters require Rust 1.96 (validated on 1.96.1) and a C compiler; SQLite is bundled. `demi-core` independently supports Rust 1.89. The examples below use Rust 1.96.1 and a disposable local database. `--offline` requires dependencies to already be in Cargo's local cache and prevents Cargo from fetching them.

```sh
DEMI_TRY_DIR=$(mktemp -d)
cargo +1.96.1 run --locked --offline -- --db "$DEMI_TRY_DIR/context.sqlite" tui
cargo +1.96.1 build --workspace --locked --offline
cargo +1.96.1 test --workspace --locked --offline
cargo +1.89.0 test -p demi-core --locked --offline
```

The scripted demo/TUI do not make live provider calls. This documentation task does **not** authorize live calls, credential inspection, or use of a real user workspace/database.

## Platform and trust limits

Demi targets **Linux and macOS**; Windows is out of scope. Current validation is Linux-only. macOS remains a target, but registered-workspace identity and native filesystem/Process operations are not implemented there and fail closed; do not infer macOS parity from Linux support.

The accepted native-execution direction—and the current opt-in Linux Process path—is **not a sandbox**. Native commands and their children run with the launching user's ordinary OS authority, which can include files outside the project, credentials, network access, and local services. A working directory or jj workspace is context, not confinement. The planned ordinary shell also inherits the launch environment. If isolation is required, run the whole harness inside an externally managed sandbox, container, or VM; Demi does not provide that boundary.

## Accepted direction (not implemented)

[ADR-0005](docs/decisions/0005-low-friction-tui-and-native-execution.md) replaces the command-heavy product direction with a conversation-first TUI: a foreground emissary remains available while durable background workers perform delegated work in the same Demi process. Reopening should restore work paused rather than schedule it automatically. By default the emissary routes substantive work to workers and chooses their reuse/parallelism; a session-only direct-work mode lets it work locally instead.

Normal native coding is intended not to require the current workspace registration/grant dance, per-operation approvals, standalone review/dispatch, or manual effect-recovery commands. Slash-driven `/code`, `/fanout`, and `/spawn` are current legacy controls, not the target UX. **Those controls and flows remain in the code until replacements are implemented; this README does not claim they are gone or that new modes exist.**

Ordinary same-user authority is a deliberate trust choice, not confinement or a spending guarantee. The working directory and jj workspaces do not protect credentials or other user-accessible files; externally managed OS isolation remains the user's responsibility. Agents remain in-process tasks, not subprocesses.

See the [accepted decision](docs/decisions/0005-low-friction-tui-and-native-execution.md), [roadmap](docs/ROADMAP.md), and [ticket index](docs/tickets/README.md) for direction and implementation status. For current architecture and security limits, see [Architecture](docs/ARCHITECTURE.md) and [Security](docs/SECURITY.md).
