# Demi

Demi is a local-first Rust coding agent with a durable, provider-neutral core and a conversation-first terminal UI. The current public command is `demi [OPTIONS]`; launching it opens the TUI (there is no `tui`, `demo`, or database-administration subcommand).

## Quick start — scripted and offline

Requires Rust 1.96.1 and a C compiler; SQLite is bundled. The default scripted provider is deterministic and makes no model-network calls. Use a disposable database:

```sh
DEMI_TRY_DIR=$(mktemp -d)
cargo +1.96.1 run --locked --offline -- --db "$DEMI_TRY_DIR/context.sqlite"
```

By default Demi stores state at `.demi/context.sqlite`. Existing current-version sessions reopen **paused**; opening the TUI does not schedule unfinished work. Send input to the visible conversation or use `/resume` to continue explicitly. `/direct` changes the foreground role for subsequent turns in this session only. Workers are durable in-process tasks, not agent subprocesses.

The scripted provider echoes input and provides a clearly labeled, non-semantic summary fixture. It does not propose tools and is not evidence of real coding quality. Selecting an external provider is a separate explicit network/cost choice; see the safety notes below. No provider, credentials, or network are needed for the quick start.

## What is implemented

- The emissary remains available while bounded in-process workers perform delegated work. Eligible model routing, default/cheap presets, session-only overrides and finite worker/fan-out limits are implemented.
- Ordinary file and Unix shell tools use the launching user's OS authority. The default emissary is inspection-only; `/direct` enables foreground file changes and shell work. Tools use the assigned working directory, but it is not confinement.
- Conversation branches preserve history and provenance; browsing or activating a branch does not rewind files, jj state, or effects. Automatic and focused `/compact` context maintenance uses nonverbatim, source-bound summaries while preserving original messages.
- Reopen is paused. Guided `/recover` offers Stop, a linked new Retry, or agent-led investigation; blocked managed-jj recovery can be explicitly confirmed in another existing directory. Old Unknown operations and leases are retained, not reset or replayed.
- User/project skill and prompt metadata is discovered automatically, with lazy inspection and an unsent prompt preview. The contextual slash picker inserts before a separate submission.
- The only public invocation is `demi [OPTIONS]`; flags configure `--db`, `--provider {scripted,openai}`, `--model`/`--model-config`, model presets and thinking/context constraints, and finite `--max-workers`/`--max-fanout` limits. Session default/cheap-model overrides are also available. There are no subcommands: former administration commands and TUI workspace/grant flags are removed, not compatibility entry points. See `demi --help` for the current list.

DMI-031–042 are Done within their bounded component contracts. **DMI-015 remains In progress and is ready for its integrated deterministic acceptance test; that formal gate has not been run.** Component acceptance, workspace test totals, and the earlier scripted/legacy workflow do not accept the integrated replacement or mark the MVP done. See [STATUS](STATUS.md), the [roadmap](docs/ROADMAP.md), and [DMI-015's readiness matrix](docs/tickets/DMI-015-mvp-coding-workflow.md#dmi-015-readiness-matrix).

## Build and test offline

The application/adapters require Rust 1.96; `demi-core` independently supports Rust 1.89. These commands run local tests and do not constitute formal DMI-015 acceptance:

```sh
cargo +1.96.1 build --workspace --locked --offline
cargo +1.96.1 test --workspace --locked --offline
cargo +1.89.0 test -p demi-core --locked --offline
```

## Platform and trust limits

Demi targets **Linux and macOS**; Windows is out of scope. The accepted final source has Linux validation only. Native macOS capabilities that are not implemented fail closed; no macOS execution or parity is claimed. Managed jj work and text-resource discovery remain unavailable/fail-closed on macOS.

Native tools have ordinary OS-user authority, including access outside the project and to same-user files, credentials, network, and local services. Shell inherits the launching environment. A working directory or jj workspace is not a sandbox; cancellation is not rollback, and joined operating-system work may wait indefinitely. Use an external sandbox/container/VM if isolation is required. See [Security](docs/SECURITY.md) and the current [acceptance evidence and limits](STATUS.md#current-acceptance-and-validation).

`docs/LEGACY-CLI.md` is a historical, non-runnable archive. Its command examples do not describe the current public CLI. No live provider, credential inspection, real user workspace/database, or old-schema conversion is authorized or required by the documented offline workflow.
