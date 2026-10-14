# Demi roadmap and work index

Start with [STATUS.md](../STATUS.md), choose the next dependency-ready ticket, and update ticket/roadmap statuses only after validation. Do not start a real-model provider or unsafe tool ahead of its documented gates.

Authoritative design: [Architecture](ARCHITECTURE.md), [Security](SECURITY.md), [decisions](decisions/). Current scripted API reference: [BOOTSTRAP-CONTRACT.md](BOOTSTRAP-CONTRACT.md). Ticket format: one numbered file per bounded deliverable in [`tickets/`](tickets/).

**Host scope: Linux and macOS only. Windows is explicitly out of scope** for implementations, CI and releases. macOS filesystem confinement/registered identity is still an implementation gap and must remain fail-closed pending a safe backend; current validation is Linux-only.

## Current state — Foundation validated

**Phase 0 is complete (scripted scope only).** The implementation extends the scripted core/TUI with a durable invocation ledger and opt-in OpenAI adapter validated against local streaming fixtures. Schema 4 adds host-derived model authority, control operations and durable awaited-child wakeup; schema 5 adds owner-managed per-agent workspace grants and durable native read-call records. Schema 6 adds separate owner evidence for explicit interrupted-call closure, without replay or effect-outcome assertions. Schema 7 adds persisted opaque root/policy registrations and confirmed standalone owner grant/revoke configuration, with fail-closed pinned-identity reconstruction. A bounded read/list/search adapter is available only through the opt-in `Runtime::start_with_tools` library API; default `Runtime::start` and the CLI/TUI do not configure or expose filesystem access. New registrations now select policy v2 with confined bounded root/nested `.gitignore` interpretation; v1 keeps explicit-only behavior until deliberate fresh registration/regrant. Ignore-policy validation passed on 2026-10-14 with Sol xhigh review CLEAN. The subsequent result-allocation increment, including the wire-depth repair, passes 158 workspace / 87 core MSRV tests and required checks; fresh independent Sol xhigh review is CLEAN. The output gate is closed. Subsequent owner scope/epoch inspection passes 159 workspace / 88 core MSRV tests and fresh Sol xhigh CLEAN review; final operational acceptance remains. See [current handoff](../STATUS.md#result-allocation-increment--2026-10-14-validated). The [handoff](research/read-tools.md#validation-evidence) retains prior owner-configuration review evidence and an undiagnosed intermittent provider-test failure from an earlier increment. Native owner APIs remain trusted-local, not authenticated RPC. There is no production Wasmtime host or complete coding workflow; ordinary notices never wake parents. See the [bootstrap contract](BOOTSTRAP-CONTRACT.md) for exact behavior.

Tickets `DMI-001`–`DMI-003` are **Done**. Evidence: workspace/MSRV tests, strict Clippy, and a real PTY smoke exercising SIGKILL recovery, explicit retry, user waits, navigation, steering, cancellation, and terminal restoration. See [STATUS.md](../STATUS.md). MVP, Self-host, and Full remain planned.

## Milestones and ordering

### 0. Foundation — scripted durable core and responsive TUI (complete)

Deliver a reproducible, local scripted experience. The user can create/navigate roots and children, inspect transcripts, send/steer/cancel/retry, and keep using the UI during a delayed scripted turn. State survives restart; no unsafe effects, authorization claims, or LLM claims. The event feed supports audit/replay by cursor, not general projection rebuild.

| Ticket | Work | Status |
|---|---|---|
| [DMI-001](tickets/DMI-001-scripted-durable-kernel.md) | SQLite kernel, command/event/mailbox model and scripted runtime | Done |
| [DMI-002](tickets/DMI-002-scripted-ratatui-control.md) | Responsive TUI for all-agent navigation and controls | Done |
| [DMI-003](tickets/DMI-003-foundation-validation.md) | Foundation regression/recovery/search validation | Done |

**Exit gate:** parent observes passing workspace tests and the documented close/reopen, control, recovery, dedupe and search scenarios. Only then can Phase 0 close and Phase 1 work start.

### 1. MVP — usable coding agent (planned; starts after Foundation validation)

Gates: first pass the read-only Wasmtime spike before any real unsafe tool; finish the bounded Rig low-level provider spike before choosing provider dependencies; validate the effect-ledger crash matrix before effectful tools. Deliver a real streaming provider, bounded scheduler and authorization model, audited tools, safe contexts, and a working coding loop. The MVP **must** include model-directed `spawn_agent`, `await_agent`, `message_agent` and `request_input`; a delegation-first root policy; and a tested one-time parent receive/wakeup when an awaited child completes. User-requested sibling fan-out is allowed only within quotas; autonomous recursive fan-out is not.

| Ticket | Work | Status |
|---|---|---|
| [DMI-004](tickets/DMI-004-wasmtime-readonly-spike.md) | Early read-only Wasmtime component proof | Done (isolated spike) |
| [DMI-005](tickets/DMI-005-rig-low-level-spike.md) | Rig low-level provider spike and decision gate | Done (low-level candidate accepted) |
| [DMI-006](tickets/DMI-006-verified-streaming-provider.md) | One real provider behind typed streaming adapter | Done (local transport validation; opt-in live access) |
| [DMI-007](tickets/DMI-007-effect-ledger-crash-matrix.md) | Durable invocation ledger and ambiguous-crash matrix | Done |
| [DMI-008](tickets/DMI-008-safe-read-tools.md) | Audited read-only coding tools | In progress (library reads, interrupted-call closure, owner configuration and versioned ignore policy implemented; result allocation and owner grant inspection validated/reviewed; final operational acceptance and CLI/TUI runtime enablement remain) |
| [DMI-009](tickets/DMI-009-workspace-path-confinement.md) | Workspace/path and symlink confinement | Done (Linux library; opt-in read host consumer); macOS backend outstanding |
| [DMI-010](tickets/DMI-010-approved-write-and-process-tools.md) | Approval-gated edits and process execution | Planned |
| [DMI-011](tickets/DMI-011-bounded-scheduler-mail-acl.md) | Bounded scheduler, model delegation, mailbox authorization | Done (local host boundary) |
| [DMI-012](tickets/DMI-012-context-search-compaction.md) | Searchable contexts and safe compaction | Planned |
| [DMI-013](tickets/DMI-013-on-demand-skills.md) | On-demand native skill/prompt resources | Planned |
| [DMI-014](tickets/DMI-014-client-command-event-api.md) | Frontend-neutral command/snapshot/event API | Planned |
| [DMI-015](tickets/DMI-015-mvp-coding-workflow.md) | MVP coding/delegation workflow and fault-injection gate | Planned |

**MVP exit gate:** reproduce inspect → bounded delegation → await/receive child result → propose edit → user approval → apply → approved test → report. Exercise request-input, explicit user-requested sibling fan-out, restart, cancellation, ambiguous effects, and the no-echo-loop wakeup behavior. No MVP completion claim without observed automated and manual evidence.

### 2. Self-host — dogfood Demi on Demi (planned; after MVP)

Use the validated MVP to inspect, edit, build and test this repository. A human remains in control and can inspect, steer or stop every agent. Demonstrate recovery and a second client independent of Ratatui. Establish measured install/runtime/backup baselines; do not invent numeric performance claims before measurement.

| Ticket | Work | Status |
|---|---|---|
| [DMI-016](tickets/DMI-016-alternative-frontend.md) | Local alternative frontend/API consumer | Planned |
| [DMI-017](tickets/DMI-017-self-host-dogfood.md) | Self-host dogfood loop and operator controls | Planned |
| [DMI-018](tickets/DMI-018-runtime-install-performance-baseline.md) | Install, backup/restore and measured runtime baseline | Planned |

**Self-host exit gate:** retain sanitized evidence from a bounded Demi-on-Demi task, including review/approval, child delegation, restart recovery, a non-Ratatui client and backup/restore. Record measured workload and environment. Only after this gate can full extension work begin.

### 3. Full — replaceable semantic frontend and portable extensions (planned; after Self-host)

Build the complete Wasmtime/WIT capability surface. Full frontend replacement means an extension can provide the **whole application semantic view and action flow**—not just tool-row renderers, themes, or prompt templates—while native platform adapters retain input/paint duties and safe fallbacks. Ship an authoring kit with portable examples in at least two guest languages; examples prove the interface only and do not promise automatic language/toolchain support. Measure performance and apply the Rust dependency policy before release.

| Ticket | Work | Status |
|---|---|---|
| [DMI-019](tickets/DMI-019-versioned-wit-tool-host.md) | Production tool WIT, capability manifest and portable authoring kit | Planned |
| [DMI-020](tickets/DMI-020-wasm-provider-world.md) | Wasm provider streaming world | Planned |
| [DMI-021](tickets/DMI-021-host-neutral-ui-contract.md) | Host-neutral semantic UI, dialogs and actions | Planned |
| [DMI-022](tickets/DMI-022-wasm-input-adapter.md) | Wasm input/editor adapter | Planned |
| [DMI-023](tickets/DMI-023-wasm-renderer.md) | Full semantic application view and tool-result renderers | Planned |
| [DMI-024](tickets/DMI-024-wasm-skill-resources.md) | Wasm skill/resource source | Planned |
| [DMI-025](tickets/DMI-025-todo-capability.md) | Durable Todo/task capability and UI | Planned |
| [DMI-026](tickets/DMI-026-helix-editor.md) | Helix-style modal editor workflow | Planned |
| [DMI-027](tickets/DMI-027-mcp-capability.md) | Permissioned MCP registry/tools | Planned |
| [DMI-028](tickets/DMI-028-marketplace-packages-trust.md) | Marketplace, packages, provenance and trust | Planned |
| [DMI-029](tickets/DMI-029-extension-parity-security-suite.md) | Full-view parity and cross-boundary security suite | Planned |
| [DMI-030](tickets/DMI-030-release-performance-install.md) | Release packaging, dependency and measured performance gate | Planned |

## Dependency graph (summary)

```text
001 -> 002,003
001,003 -> 004,005,007
001,005,007 -> 006
001,004 -> 009
001,007,009,011 -> 008
004,007,008,009,011 -> 010
001,003 -> 011,012
001 -> 013
001,003,011 -> 014
006-014 -> 015
014,015 -> 016
015,016 -> 017 -> 018
004,007,014,018 -> 019
006,019 -> 020
014,016,019 -> 021
019,021 -> 022,023,024
014,019,021 -> 025
022 -> 026
010,019 -> 027
013,019,024 -> 028
019-028 -> 029
018,028,029 -> 030
```

Each ticket states its own dependencies and acceptance evidence; that list is authoritative if this summary is stale. Direct dependencies make phase gates visible: DMI-005 waits for Foundation validation; DMI-019 waits for the Self-host exit; and DMI-030 waits for measured baselines plus full parity/security validation. Parallelize only within those gates. `DMI-004` specifically precedes `DMI-010`; no real unsafe tool may ship before the spike, path policy and effect-ledger gates.

## Next-session handoff

1. Read [STATUS.md](../STATUS.md) and the [DMI-008 handoff](research/read-tools.md). Proceed to single-scope opt-in TUI read-host integration and its [final operational acceptance checks](research/read-tools.md#operational-acceptance-before-runtime-opt-in). Owner `workspace-grant AGENT` inspection is delivered. Reconstruct the selected scope before runtime recovery/provider/terminal startup; test fail-closed invalid/replaced/unsupported scopes and defaults, resolve mixed-scope tool advertising, and document offline explicit child grants. The result-allocation gate is closed: 16 KiB host / 36 KiB paired envelope / 64 KiB total projection allocation and message-only wire repair pass required checks and fresh independent Sol xhigh review. Preserve the 63-level nested-schema/completed-pair regression and exact IDs. Versioned `.gitignore` filtering is implemented: preserve v1 semantics and v2 confined per-operation rules, with explicit owner prefixes/protected paths always winning. Standalone owner registration/grant/revoke is delivered: preserve schema-7 opaque root/policy bindings, fail-closed identity reconstruction and deliberate fresh registration/regrant after reboot or identity/policy changes. No ambient CWD or child inheritance. Explicit interrupted-call closure is implemented via Store and confirmed CLI; preserve its no-replay, ambiguity and ordering guarantees. DMI-009 confinement and DMI-011 host-authorized delegation pass their gates; DMI-006 provider and DMI-007 ledger gates pass. Wasmtime/Rig spike evidence lives in `research/` and runnable tests in `../spikes/`.
2. Run the foundation tests first; preserve current crash/recovery/control behavior. Run spike suites on Rust 1.96.1 separately from core MSRV tests.
3. Check API details against [`model.rs`](../crates/demi-core/src/model.rs), and reconcile the temporary contract when implementation changes.
4. Context/compaction (`DMI-012`), on-demand skills (`DMI-013`) and client API (`DMI-014`) are also dependency-ready. Do not bypass their gates to ship unsafe tools.
