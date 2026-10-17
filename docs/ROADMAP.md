# Demi roadmap and work index

Start with [STATUS.md](../STATUS.md), choose the next dependency-ready ticket, and update ticket/roadmap statuses only after validation. Do not start a real-model provider or unsafe tool ahead of its documented gates.

Authoritative design: [Architecture](ARCHITECTURE.md), [Security](SECURITY.md), [decisions](decisions/). Current scripted API reference: [BOOTSTRAP-CONTRACT.md](BOOTSTRAP-CONTRACT.md). Ticket format: one numbered file per bounded deliverable in [`tickets/`](tickets/).

**Host scope: Linux and macOS only. Windows is explicitly out of scope** for implementations, CI and releases. macOS filesystem confinement/registered identity is still an implementation gap and must remain fail-closed pending a safe backend; current validation is Linux-only.

## Current state — Foundation validated

**Phase 0 is complete (scripted scope only).** The implementation extends the scripted core/TUI with a durable invocation ledger and opt-in OpenAI adapter validated against local streaming fixtures. Schema 4 adds host-derived model authority, control operations and durable awaited-child wakeup; schema 5 adds owner-managed per-agent workspace grants and durable native read-call records. Schema 6 adds separate owner evidence for explicit interrupted-call closure, without replay or effect-outcome assertions. Schema 7 adds persisted opaque root/policy registrations and confirmed standalone owner grant/revoke configuration, with fail-closed pinned-identity reconstruction. A bounded read/list/search adapter is available through opt-in `Runtime::start_with_tools` or explicit `tui --read-workspace SCOPE`, with per-agent grants. The TUI reconstructs one saved registration before provider construction/recovery/terminal entry; defaults and demo do not expose files. New registrations select policy v2 with confined bounded root/nested `.gitignore` interpretation; v1 keeps explicit-only behavior until deliberate fresh registration/regrant. DMI-008 is done for its documented Linux read-only scope; no macOS parity or complete coding workflow is implied. See [current handoff](../STATUS.md#result-allocation-increment--2026-10-14-validated). The [read-tool handoff](research/read-tools.md#validation-evidence) retains historical review evidence and an undiagnosed intermittent provider-test failure from an earlier increment. Native owner APIs remain trusted-local, not authenticated RPC. DMI-010 now has separately accepted schema-8 approval/preflight/base-writer boundaries, schema-9 parking and exact-request core lifecycle, and inert trusted-host proposal mapping/revalidation. The core lifecycle is scoped to 212 workspace / 118 core MSRV tests; the mapper to 219 / 118; each has its own clean independent Sol xhigh review. The latest distinct library-only `write_parked(&Store, ParkedDispatch)` connection is based on the mapper revision and has been validated at 226 workspace / 118 core tests with required checks and a fresh independent Sol xhigh review CLEAN. That writer checkpoint connects the parked receipt to filesystem execution and the exact result pair, without runtime scheduling, model/CLI offers or an owner decision UI. Its evidence does not accept the later runtime or owner-review increments documented below. See the [accepted parked-writer checkpoint](../STATUS.md#library-only-parked-writer-connection--2026-10-15-accepted), [schema-9 checkpoint](../STATUS.md#schema-9-inert-parked-approval-increment--2026-10-15-accepted) and [approval handoff](research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted). The subsequent bounded host-neutral runtime contract is accepted at **237 workspace / 129 core MSRV tests**, with independent Sol xhigh review CLEAN after one fix round. It supplies only explicit offline-host scheduling, not a concrete writer adapter. The subsequent standalone `review-file-edit APPROVAL_ID` owner surface passes **246 workspace / 129 core MSRV tests** and independent Sol xhigh CLEAN (one round / zero fixes): private escaped review, exact approve/deny and stale-state handling, without scheduling or executing. The next concrete borrowed-receipt `ApprovedFileWriteHost` increment is now accepted at **255 workspace / 129 core MSRV tests**, with required checks and independent Sol xhigh CLEAN (one logical round / zero fixes, one format-corrective reviewer). Explicit trusted-library runtime callers can perform real Linux writes; product CLI/TUI dispatch and model Write offers remain disabled. The subsequent bounded library-only proposal route is now accepted at **273 workspace / 141 core MSRV tests**, independent Sol xhigh CLEAN (one round / zero fixes). It admits genuine provider/run/Write-grant scope/epoch before typed preflight, parks transactionally and retains mapping capacity/lease through joined drain; it offers no tool, approves nothing and never dispatches. The subsequent offline Write-grant configuration prerequisite is accepted at **281 workspace / 141 core MSRV tests**, independent Sol xhigh CLEAN (one completed round / zero fixes; initial usage-limit block resumed after owner continuation). Owners can inspect, grant a checked registered scope or revoke Write permission independently of Read/Process; these commands never approve, schedule or dispatch. The subsequent nonmutating `check-write-workspace` diagnostic is accepted at **288 workspace / 141 core MSRV tests**, independent Sol xhigh CLEAN (two rounds / one test-helper fix). It validates a proposed registration/optional identical Read ID and reports grant match/epoch with product Write always disabled; it is not actual startup/advertising proof. The subsequent registered-startup/library exact-grant advertisement increment is accepted at **299 workspace / 145 core MSRV tests**, independent Sol xhigh **CLEAN** (three rounds / two documentation-only fixes). Shared registration validation precedes the provider factory; real product Read startup uses it with Write omitted. Explicit library proposal definitions are filtered by exact current per-agent Write grants; no product Write flag/offer/dispatch is enabled. The subsequent real subprocess proposal/discovery/private review/inert reopen fixture is accepted at **301 workspace / 145 core tests**, independent Sol xhigh **CLEAN** (one completed round / zero fixes). The subsequent core-only confirmed `close-approval-call` owner surface is accepted at **313 workspace / 145 core tests**, independent Sol xhigh **CLEAN** (one round / zero review fixes). The subsequent provider-free exact-owner dispatch library route is accepted at **325 workspace / 156 core tests**, independent Sol xhigh **CLEAN** (one round / zero fixes). Next full offline real-subprocess dispatch/failure/restart/privacy/drain acceptance and review; final product startup/activation remains staged behind that gate. Keep product Write offers/dispatch disabled until validated and independently reviewed. [Current checkpoint](../STATUS.md#provider-free-write-dispatch) · [Ordered gate](research/approved-effects.md#offline-write-workspace-grants-2026-10-16). Process execution remains a later separately consented contract. There is no production Wasmtime host or complete coding workflow; ordinary notices never wake parents. See the [bootstrap contract](BOOTSTRAP-CONTRACT.md) for exact behavior.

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
| [DMI-008](tickets/DMI-008-safe-read-tools.md) | Audited read-only coding tools | Done (Linux; explicit single-scope TUI opt-in and offline operational review passed; defaults tools-disabled) |
| [DMI-009](tickets/DMI-009-workspace-path-confinement.md) | Workspace/path and symlink confinement | Done (Linux library; opt-in read host consumer); macOS backend outstanding |
| [DMI-010](tickets/DMI-010-approved-write-and-process-tools.md) | Approval-gated edits and process execution | In progress — provider-free exact-owner dispatch accepted (325 workspace / 156 core tests), Sol xhigh CLEAN;  next full real-subprocess dispatch/failure/restart/privacy/drain acceptance/review; product Write activation/dispatch still gated, no processes |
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

1. Read [STATUS.md](../STATUS.md), [DMI-010](tickets/DMI-010-approved-write-and-process-tools.md), architecture/security and relevant ADRs. DMI-008's [operational gate](research/read-tools.md#operational-acceptance-before-runtime-opt-in) is closed for bounded Linux reads: explicit single-scope TUI startup, offline pairing/denial/failure-order tests and independent Sol xhigh review pass. The active P0 is DMI-010. Historical schema-8, preflight and base-writer checkpoints remain separately scoped; the accepted core-only parked lifecycle is 212 workspace / 118 core MSRV tests, and inert typed mapping/revalidation is 219 / 118, each with its own clean independent review. The subsequent library-only `write_parked` connection from `7407cfa8` is accepted at 226 workspace / 118 core tests, required checks, and independent Sol xhigh CLEAN (one round, zero fix rounds). Preserve Linux/direct-child/512-byte/metadata/privacy and ordinary atomic-save/no-strict-CAS limits. The subsequent bounded runtime contract now passes 237 workspace / 129 core MSRV tests and independent Sol xhigh review CLEAN (two rounds / one fix). It preserves same-Store ownership and active capacity through effect drain, explicit dispatch and no replay, but only offline hosts implement it. The subsequent standalone owner CLI review/approve/deny surface is accepted at 246 workspace / 129 core MSRV tests, independent Sol xhigh CLEAN (one round / zero fixes). It never starts a runtime or executes a write; parked proposals still originate only from trusted library callers. The subsequent concrete `ApprovedFileWriteHost` adapter is accepted for explicit trusted-library runtime use at 255 workspace / 129 core MSRV tests and independent Sol xhigh CLEAN (one logical round / zero fixes; one format-corrective reviewer). The host borrows the exact receipt, joins filesystem cleanup and leaves runtime finalization intact; owned writer APIs remain compatible. The subsequent explicit library-only proposal route is accepted at 273 workspace / 141 core MSRV tests, independent Sol xhigh CLEAN (one round / zero fixes). It captures current genuine provider/run/task/Write-grant scope/epoch before observation, parks only under that captured epoch and retains mapping capacity/Store lease through joined drain; no offers, decisions or dispatch. The subsequent offline owner Write-grant setup is accepted at 281 workspace / 141 core tests, independent Sol xhigh CLEAN (one completed round / zero fixes, initial quota-blocked launch resumed after owner continuation). It reuses saved registration/core epochs and enables no runtime/effect. The subsequent nonmutating configuration-check prerequisite passes 288 workspace / 141 core tests, independent Sol xhigh CLEAN (two rounds / one test-helper fix). Parent reproduced the new fixture's lock-open race on repeated run 10; bounded typed pre-operation contention retry plus a seventh fixture pass 50 default-parallel repeated suites and final required checks. This neither changes product code authorization nor diagnoses historical provider transients. The checker validates a proposed registration and optional same opaque Read ID, reports Write grant match/epoch and always product Write disabled, and is not actual startup readiness/advertising proof. The next registered-startup/library advertisement increment is accepted at 299 workspace / 145 core tests, independent Sol xhigh CLEAN (three rounds / two documentation-only fixes). `startup::prepare` validates one selected registration before its provider factory, with identical optional Read/Write IDs and no model reads from Write-only selection. Actual library provider requests include the opt-in definition only for exact current per-agent Write grants. The real product Read path uses the shared helper with Write omitted; no combined runtime or product Write flag/offer/dispatch is enabled, and raw Runtime callers have no credential-order guarantee. Final product startup/activation stays staged until the remaining gate passes. The subsequent real subprocess handoff fixture is accepted at 301 workspace / 145 core tests, independent Sol xhigh CLEAN (one completed round / zero fixes; initial quota-blocked launch resumed after owner continuation): actual library-runtime proposal, paginated CLI discovery/private abort/approval and inert pending/approved restarts with independent-root progress/privacy. The new confirmed core-only `close-approval-call` owner wrapper is accepted at 313 workspace / 145 core tests, independent Sol xhigh CLEAN (one round / zero review fixes). Closure is not reconciliation or Retry and does not recover/schedule/access files; `close-native-call` remains native-only. The new `Runtime::start_write_dispatch` library constructor takes no provider and skips recovery/provider scheduling while reusing exact dispatch/admission/finalization/drain. Parent validation passes at 325 workspace / 156 core tests; independent Sol xhigh review CLEAN (one round / zero fixes). It preserves unrelated ready/running/provider records and does not schedule successful follow-ups; owners recover crashes explicitly. **Next:** extend the existing real-subprocess handoff through explicit provider-free real-writer dispatch/failure/restart/privacy/drain acceptance plus independent review. In-process/reopen fixtures do not close that operational gate. Never approve/dispatch automatically; keep model-facing product Write offers and CLI/TUI write dispatch disabled until the complete gate passes. A combined runtime, generalized registry or new UI framework is not required by this prerequisite. Do not infer arbitrary direct trait-future drop safety; direct callers must await and finalize explicitly. Process argv/cwd/environment/output/deadline/cancellation needs a later separate consent/contract. See the [current provider-free dispatch handoff](../STATUS.md#provider-free-write-dispatch), [checker/planned policy](research/approved-effects.md#offline-write-workspace-check-2026-10-16), [ordered operational gate](research/approved-effects.md#offline-write-workspace-grants-2026-10-16), [owner command contract](research/approved-effects.md#standalone-parked-file-edit-review-command-dmi-010-partial) and [runtime contract](research/approved-effects.md#bounded-approved-write-runtime-scheduling-dmi-010-partial). Keep the ticket partial until full write/process/UI acceptance. Preserve DMI-008's registered identity/policy, no CWD/inheritance, exact pairs/output bounds and explicit interrupted-call closure/Retry guarantees. Mixed-scope offers are currently denied at the host, not filtered. macOS confined access remains fail-closed. Wasmtime/Rig spike evidence lives in `research/` and runnable tests in `../spikes/`.
2. Run the foundation tests first; preserve current crash/recovery/control behavior. Run spike suites on Rust 1.96.1 separately from core MSRV tests.
3. Check API details against [`model.rs`](../crates/demi-core/src/model.rs), and reconcile the temporary contract when implementation changes.
4. Context/compaction (`DMI-012`), on-demand skills (`DMI-013`) and client API (`DMI-014`) are also dependency-ready. Do not bypass their gates to ship unsafe tools.
