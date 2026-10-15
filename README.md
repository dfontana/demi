# Demi

A minimal Rust coding-agent project: a small durable kernel, first-class in-process agents, and replaceable interfaces. **Durable multi-agent foundation with an opt-in OpenAI adapter; not yet a coding agent.**

The destination is a delegation-first assistant with SQLite-backed searchable context and capability-scoped Wasmtime extensions for tools, providers, frontends, input, rendering, and skills. Ratatui is the first frontend, not the core architecture.

## Platform scope

**Linux and macOS only. Windows is explicitly out of scope** for implementation, testing and releases; Demi does not maintain Windows-specific code paths. The workspace rejects other host targets at compile time. Upstream dependencies may still list Windows packages in Cargo lockfiles; those are not Demi platform support.

Validation so far is on Linux. The confined filesystem and persisted workspace-identity backend is currently Linux-only; macOS remains in scope but these operations fail closed until a safe native backend is implemented and tested.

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

This sends bounded conversation context to OpenAI and may incur cost. Use a separate database to avoid sending existing scripted conversations: ready agents in the selected store are scheduled at startup. Keys are not accepted on the command line. The adapter has been tested against local HTTP/SSE fixtures, **not a live provider**. The default CLI/TUI host can execute four bounded agent-control operations; selecting OpenAI alone does not expose filesystem tools. The TUI can explicitly opt into three bounded native reads for one registered scope with `--read-workspace SCOPE`; agents still need an explicit grant for that exact scope, and child grants are never inherited. Without the flag, TUI and demo remain tools-disabled and the scripted default does not propose reads. Store open/migrations happen first; startup then reconstructs the scope before provider construction (including credential access), runtime recovery/scheduling, frontend root creation or terminal entry. Missing, replaced or unsupported registrations fail closed. One selected host does not serve every saved grant: definitions may be offered to differently granted agents, but the host denies those calls without content. Ready agents throughout the selected database are scheduled normally, not only the visible TUI root. No runtime/CLI/model-facing workspace-write or process tool is installed. A separate Linux-only approved atomic writer is accepted only as a trusted library API after a post-staging cleanup fix and fresh independent review; it is not connected to a model offer or UI. The current schema-9 lifecycle adds exact-request owner approval, explicit single-winner start, fenced completion and conservative failure handling for parked writes. The library-only `file_edit::write_parked(&Store, ParkedDispatch)` now connects that distinct receipt to the filesystem writer without converting or cloning it: it checks the live receipt and persisted provider-to-request mapping before filesystem observation, rechecks live authority after staging, then rechecks the path/policy/before-state/root/metadata before rename. Success records the fixed result under the original provider call ID before deferred mail; any started failure returns `parked write failed; outcome unknown`, creates no result pair and is never replayed automatically. This integration is trusted library plumbing, not authenticated owner consent or a decision UI; its parent validation and independent review are accepted within this library-only boundary. Runtime/model/CLI write offers and process execution remain disabled; `write_approved` remains a separate intermediate-completion path. See the [accepted parked-writer contract and evidence](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted). Writes remain Linux-only, direct-child replacements of existing nonempty UTF-8 single-link files (512 bytes per side); this is ordinary atomic-save, not strict CAS, and a crash may leave a `.demi-write-*` file for manual inspection. macOS returns unavailable without writing. Selecting an external provider remains a separate network opt-in. macOS read support fails closed. Workspace content can be persisted in the sensitive local database and sent to an external provider only when explicitly selected. Redaction is limited, not general secret detection. Interrupted provider calls require explicit retry; billing may duplicate. Ambiguous parked writes require explicit pair closure and effect reconciliation before Retry.

In the TUI:

- `/spawn worker Explain this repository` creates a child under the viewed agent.
- `/code TEXT` delegates one child before root model work; `/fanout N TEXT` explicitly requests a bounded sibling batch. These are task policies and do not expose the separate library writer.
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
cargo run --locked -- close-native-call <native-invocation-id> --evidence "non-secret closure note" --confirm
```

`recover` classifies interrupted work but never replays external effects. Reconciliation requires explicit `--confirm`; evidence is an operator assertion, not rollback or external verification. Never include credentials or secrets. Resolve ambiguous unsafe/reconcilable effects before retrying. `/retry` and retrying provider work can duplicate provider cost.

For interrupted native calls, quit the TUI, inspect `effects`, run `recover`, and use `close-native-call` if a missing result must be paired with an `interrupted` error. Closure retains unknown effect state and separate owner evidence; it does not reconcile or replay the effect, enable tools, or retry the agent. Identical evidence is idempotent; conflicting evidence is rejected. Restart with `tui --read-workspace SCOPE` and use `/retry` explicitly if the agent is in `needs_attention`; granting a scope does not retry work. Cancelled agents stay cancelled.

### Workspace configuration and explicit TUI read opt-in

Close the TUI first. For example, create an agent (or `/code` child) in TUI and quit, use `agents` to find its exact ID, then register and grant a scope to that agent. Inspect the result with `workspace-grant`; registration/granting is offline and does not schedule, retry or enable tools. Start the read-enabled TUI explicitly with `cargo run --locked -- --db PATH tui --read-workspace SCOPE_FROM_REGISTRATION`. Ready agents in the selected database are scheduled at startup, not just the currently visible root.

A `/code` child receives no parent grant. To enable its reads, quit, grant that exact child, and restart with the same explicit scope. An idle child needs new input; a child in `needs_attention` needs explicit `/retry`. Grants do not wake or retry agents. A reboot requires fresh registration and explicit regrant. Use the same `--db PATH` for all commands:

```sh
cargo run --locked -- --db PATH register-workspace /absolute/workspace --ignore private --confirm
cargo run --locked -- --db PATH list-workspaces
cargo run --locked -- --db PATH grant-workspace AGENT_ID SCOPE_FROM_REGISTRATION --confirm
cargo run --locked -- --db PATH workspace-grant AGENT_ID
cargo run --locked -- --db PATH revoke-workspace AGENT_ID --confirm
```

Registration returns a fresh opaque scope with saved root identity and policy; grant revalidates it. `workspace-grant AGENT_ID` reports the current `{agent_id, scope, epoch}` as JSON without touching the workspace or recovering/scheduling runs. Null scope with epoch 0 means never configured; revocation retains an advanced epoch. This inspection is not proof of a usable registration or active host. No CWD inference or child inheritance. Linux identity checks fail closed on replacement or unsupported facilities; **reboot requires a new registration and explicit regrant**. New registrations use policy v2: bounded, confined `.gitignore` matching with nested rules and negation, always subordinate to built-in protection and explicit ignored prefixes. Existing v1 scopes retain explicit-only behavior; opt into v2 by registering afresh and deliberately regranting. Rules are reloaded per operation, not saved as file contents in the descriptor. Configuration alone never enables filesystem tools: only `tui --read-workspace SCOPE` installs the reconstructed single-scope host; demo and TUI without the flag remain tools-disabled. These mutable filters are bounded, not an atomic snapshot or secret detection. [Policy and bounded-output details](docs/research/read-tools.md#versioned-gitignore-policy).

## What exists

- Transactional agent hierarchy, command deduplication, transcripts, mailboxes, event log, FTS5 search.
- Bounded in-process provider tasks, one turn per agent, and a reserved root slot.
- Frozen turn input, generation-fenced results, subtree cancellation, and explicit crash recovery.
- Invocation intent/start/outcome ledger, conservative unknown-effect handling and confirmed operator reconciliation.
- Opt-in bounded OpenAI streaming transport; model selection, usage, structured errors and tool-call identity survive restart.
- Schema-v4 host-authorized spawn/await/message/input controls, finite grants/quotas and immutable task/attempt outcomes; schema-v5 durable workspace grants and native read-call records; schema-v6 explicit interrupted-call closure evidence; schema-v7 immutable workspace registrations and standalone owner grant/revoke commands.
- A Linux-only library API for approved atomic replacement of supported existing files; it consumes a single-winner receipt and is accepted only as a library API, not runtime/model/UI enabled. The separate `write_parked` connection is also accepted only as trusted library plumbing. See the [approval handoff](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted) for evidence and limits.
- The core-only parked Write lifecycle exposes trusted-local `approve_parked_approval(exact_request)` and explicit `start_parked_effect(exact_request)`. Approval leaves the run in `waiting_approval`, including across restart; only an explicit start can win a non-Clone `ParkedDispatch`, transition the run to `running`, and consume root/child admission. It remains a distinct receipt from `ApprovedDispatch`. The host can point-check `parked_dispatch_live`; successful completion records fixed `{"ok":true}` under the original provider call ID before deferred mail, while started failures remain unknown and require explicit fenced closure/reconciliation. No automatic dispatch or replay occurs. A trusted-host typed mapping/revalidation API and library-only `write_parked` integration are now present; the latter preserves receipt type, checks persisted proposal mapping and live/file state, and connects successful writes to the exact result-pair lifecycle. The connection has its own accepted validation/review checkpoint; earlier lifecycle and mapper evidence remains scoped to those increments. See the [approval handoff](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted). The CLI/TUI only label the state; there is no authenticated owner decision UI, runtime/model/CLI write offer or process executor.
- Durable child-completion notifications and user request/reply waits.
- Headless demo, inspection CLI, and interactive Ratatui frontend.

**Not yet:** a complete coding workflow, production Wasmtime host, MCP, Helix input, package management, or a production security boundary. The explicit single-scope TUI read path is partial; default CLI/TUI do not expose files. Awaited results wake parents exactly once; ordinary notifications do not. Interrupted requests require explicit retry; external effects will never be advertised as exactly-once.

## Build and verify

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
python3 scripts/smoke_tui.py  # Unix: real PTY, crash/restart, terminal restoration
```

## Continue building

Start at **[STATUS.md](STATUS.md)**. The [roadmap](docs/ROADMAP.md) contains **30 implementation tickets** from foundation → MVP → self-hosting → full extension surface. The Wasmtime/Rig gates, invocation ledger and provider adapter now pass. Confined Linux reads are integrated through a partial, opt-in host; the TUI has an explicit single-scope `--read-workspace` flag, while default TUI/demo remain tools-disabled. DMI-008's documented Linux read-only acceptance and independent review pass. DMI-010's exact-operation approval, typed preflight and Linux library-only writer are present; the base writer's checks and fresh independent review apply to that library capability only. Its ordinary atomic-save/no-strict-CAS contract and platform/target limits remain. The current parked lifecycle and inert typed mapping/revalidation have separately recorded parent checks and CLEAN reviews, scoped in the [approval handoff](docs/research/approved-effects.md#trusted-host-typed-file-edit-proposal-mapping-inert-dmi-010-increment). The library-only `write_parked` connection joins the parked receipt to the writer/result lifecycle and has a separate accepted validation/review checkpoint; see the [approval handoff](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted). The historical schema-9 park/deny/interrupted-closure checkpoint remains accepted; private request bytes stay outside provider context while the original model proposal remains ordinary conversation context. The subsequent bounded host-neutral runtime contract is now accepted with offline fixtures and independent review: explicit exact-request dispatch retains worker capacity/Store ownership through cancellation and shutdown drain, with no automatic replay. No production host or concrete writer adapter exists. Next: bounded trusted-owner review/approve/deny, then deliberate writer adaptation and integration review. See the [current checkpoint](STATUS.md#bounded-approved-write-runtime--accepted). Keep runtime/CLI/model write offers disabled until every gate passes. Process argv/cwd/environment/output/deadline/cancellation remains later and separately consented. Authorized delegation, standalone workspace registration/grant/revoke configuration, per-agent grant inspection and explicit interrupted-proposal closure are available. See the [read-tool details](docs/research/read-tools.md) for policy and limitations. Spike workspaces under `spikes/` have separate lockfiles; test them on Rust 1.96.1. Test kernel compatibility with `cargo +1.89.0 test -p demi-core --locked`.

- [Architecture](docs/ARCHITECTURE.md) · [ADRs](docs/decisions/README.md)
- [Security and trust model](docs/SECURITY.md)
- [Current core contract](docs/BOOTSTRAP-CONTRACT.md)
- [Pi extension requirements](docs/research/extension-requirements.md)
- [Contributor/agent instructions](AGENTS.md)

Development uses Jujutsu. Licensing and distribution terms remain an owner decision before public release.
