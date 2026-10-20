# Demi

Demi is a local-first Rust agent project with a durable, provider-neutral core and a Ratatui interface. **The replacement TUI now starts paused with ordinary native inspection available by default; direct mode enables ordinary native file/shell work for subsequent turns.** DMI-031–036 and DMI-040/041 have bounded accepted scopes; DMI-034's managed jj lifecycle is Done within its bounded contract. DMI-037's conversation-tree implementation exists and passes final Linux validation, but remains In progress and unaccepted after a final report-only review found one MEDIUM correctness issue. The overall implementation remains partial and is not yet the integrated coding workflow or a production security boundary.

## What works today

- The default `tui` and legacy `demo` use a deterministic scripted provider and make no model-network calls. The scripted provider does not propose tools, so it does not exercise native tool routes.
- The product TUI opens **PAUSED**. Opening alone schedules no Ready work; user input to the visible target or explicit `/resume` activates that conversation. `/direct` is session-only and changes the role for subsequent turns. Other Ready conversations are not scheduled merely because the current product TUI opened.
- Ordinary native inspection is available by default. The emissary role is inspection-only; `/direct` enables file mutation and shell tools for subsequent turns. This uses the launching user's ambient OS authority: cwd is not confinement, and shell inherits the launch environment, including variables that may contain credentials; no credential-stripping guarantee is made. No per-operation approval or per-agent workspace registration/grant is required by this replacement path.
- OpenAI is a separate provider opt-in that sends conversation context and may incur cost. Its adapter reads `OPENAI_API_KEY` from the launch environment; keys are not command-line arguments. The eligible model pool, default/cheap presets, per-assignment routing, and TUI model controls are implemented; session worker/fan-out limits and their TUI commands are implemented too. DMI-032/033 are accepted within bounded scopes after fresh review and parent validation; see [STATUS](STATUS.md).
- The slash picker inserts a suggestion and requires a later submission; the TUI shows the current mode and input target. Conventional user/project skill and prompt metadata is discovered automatically without a project trust prompt; skill bodies and companion files are lazy and provenance-bearing through one inspect tool. Prompt templates expand only in the unsent editor and show a scrollable preview; refresh requires restarting the TUI. Linux discovery is supported; the macOS resource backend fails closed and has not been run. `/code`, `/fanout`, and `/spawn`, and the old TUI `--read-workspace`, `--write-workspace`, and `--process-*` flags are retired. Legacy owner CLI configuration/review/dispatch commands remain pending DMI-042; they do not activate the current native TUI route. Agents/workers remain in-process tasks, not agent subprocesses.
- **DMI-034 is Done within its bounded contract.** Assigned absolute cwd is durably pinned to the task epoch and exact native run; NativeFile/Shell use it per dispatch. Managed operations coordinate owned workspaces in existing jj repositories, including colocated Git metadata, without automatic init/conversion or a separate Git layer. Lifecycle and result ownership are durable; integration is limited to distinct owned targets and always requires semantic validation. Cwd/jj workspaces are execution context, not confinement. Linux `jj_workspace` Work is available; macOS Work fails closed and was not run. See [current acceptance, evidence, and limits](STATUS.md#dmi-034-managed-existing-jj-lifecycle-accepted-2026-10-20).
- DMI-031's native role/policy core, DMI-040's lazy text-resource discovery/editor integration, and DMI-041's slash picker/TUI integration are Done within bounded scopes. DMI-032/033 orchestration, model routing, and worker/fan-out limit controls, and DMI-035/036 native file/shell adapters are Done within bounded scopes after fresh review and parent validation; their five prior findings remain preserved as historical resolved evidence. Integrated DMI-015 acceptance remains open. See [STATUS](STATUS.md) for review history, validation evidence, and the next action.

For historical CLI/TUI option and owner-workflow details, see the [legacy guide](docs/LEGACY-CLI.md). It labels retired TUI flags and slash controls as historical, non-runnable examples. Current product behavior and implementation status are summarized here and in [STATUS](STATUS.md).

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

Demi targets **Linux and macOS**; Windows is out of scope. Current validation is Linux-only. Legacy registered-workspace identity and confined filesystem/Process routes fail closed on macOS; the replacement native file/shell path has not established macOS parity. Do not infer macOS support from Linux evidence.

The current native file/shell path is **not a sandbox**. Tools run with the launching user's ordinary OS authority, which can include files outside the project, credentials, network access, and local services. A working directory or jj workspace is context, not confinement. The shell inherits the launch environment. If isolation is required, run the whole harness inside an externally managed sandbox, container, or VM; Demi does not provide that boundary. Do not infer macOS parity from Linux evidence.

## Replacement status and remaining work

[ADR-0005](docs/decisions/0005-low-friction-tui-and-native-execution.md) defines the conversation-first TUI target. The current partial path provides paused startup, input/resume activation, emissary inspection, session-only direct mode, ordinary native file/shell tools, per-assignment model routing, and worker/fan-out limit controls. DMI-034's execution-directory and managed existing-jj lifecycle are Done within its bounded scope; DMI-040's automatic lazy resource discovery/editor preview are also delivered within bounded scope. DMI-037's durable tree, branch-fenced activation, `/tree`/double-Escape UI, and import implementation exist, and all six parent-observed Linux checks pass. It remains In progress and **unaccepted**: final independent round-3 report-only review returned CHANGES_REQUIRED for stopped ancestral proposals rejected when the source agent epoch has not advanced. See the [DMI-037 handoff](STATUS.md#dmi-037-final-review-report-only-2026-10-20) for the precise reproducer, limits, and next repair. The old slash scheduler commands and TUI workspace/process flags have been removed as a breaking change. The integrated emissary/worker workflow remains incomplete: DMI-038/039/042 and the DMI-015 gate remain open.

DMI-031–036 and DMI-040/041 are Done only within their documented bounded scopes; DMI-015 and DMI-037 are In progress, and later redesign work remains open. Do not infer backward compatibility, old-schema migration, macOS parity, or live-provider authorization. See the [roadmap](docs/ROADMAP.md), [ticket index](docs/tickets/README.md), and [current evidence/gaps](STATUS.md). For detailed architecture and security limits, see [Architecture](docs/ARCHITECTURE.md) and [Security](docs/SECURITY.md).
