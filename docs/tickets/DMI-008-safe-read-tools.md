# DMI-008 — Audited read-only coding tools

- **Phase / priority:** 1 MVP / P0
- **Status:** In progress — bounded library integration, explicit interrupted-proposal closure, standalone owner workspace configuration and versioned `.gitignore` policy implemented; practical result sizing and CLI/TUI runtime enablement remain. [Current evidence and next actions](../research/read-tools.md)
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-007](DMI-007-effect-ledger-crash-matrix.md), [DMI-009](DMI-009-workspace-path-confinement.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md)
- **Design:** [Security](../SECURITY.md), [DMI-004](DMI-004-wasmtime-readonly-spike.md)

## Deliver

Provide a small native read-only set (`read_file`, `list_files`, literal `search`) through the shared invocation and permission pipeline. Host policy, not tool annotations or model claims, defines the effect as read-only. No write, shell, process or network capability belongs in this ticket.

## Delivered bounded library increment

- `demi_core::native::NativeToolHost` is provider/filesystem neutral. `demi-workspace::host::NativeReadHost` binds immutable opaque scope keys to pinned `ReadOnly` capabilities; models cannot select a root, scope, grant or policy.
- Schema 5 persists per-agent workspace grant scope/epoch and native proposal/result identity. Grants are owner-set and never inherited by children. `Runtime::start_with_tools` is the explicit opt-in; `Runtime::start`, CLI and TUI remain unchanged and do not expose filesystem access.
- Native calls use a durable host invocation ID distinct from the provider's `call.id`. Proposal, exact paired result and transcript update are persisted; `Invocation.native_call` exposes call ID, status, allowlisted error code and optional owner closure evidence, not file content.
- Scope/grant and run generation are checked at actual blocking-worker dispatch after capacity wait, and again before output is committed. Revocation prevents a not-yet-started call and suppresses stale output. A filesystem syscall already authorized and started cannot be preempted.
- One native tool call is accepted per provider round and it consumes the same finite per-task tool-round budget as control calls. Child notices/input are projected after the assistant-call/tool-result pair.
- Runtime workers are bounded by a Store-shared permit set. The first tools-enabled runtime fixes capacity for that Store and clones; a changed capacity is rejected on later runtime starts.

Schema 7 now persists immutable opaque workspace registrations. The adapter reconstructs pinned roots against saved Linux device/inode/mount/birth-time/boot identity and versioned policy, failing closed on mismatch or unsupported facilities. Standalone confirmed CLI register/list/grant/revoke commands configure the Store without enabling filesystem execution in demo/TUI. Reboot requires fresh registration and deliberate regrant. Raw Store/host-builder APIs remain trusted and unchecked; use the registered adapter workflow for persisted verification. New registrations now use policy v2 with confined bounded root/nested `.gitignore` rules; saved v1 scopes retain explicit-only semantics. Negation cannot override excluded parents, protected paths or owner prefixes. Rules reload per operation, not as persisted file contents or an atomic snapshot; the documented pinned matcher dialect is not exact Git parity. This is not a complete coding agent. Latest parent validation (2026-10-14): 149 workspace tests, 82 core MSRV tests, fmt/strict Clippy/build/PTY pass; independent Sol xhigh ignore-policy review CLEAN in one round. Historical owner-configuration review was CLEAN; its intermittent provider-suite failure remains undiagnosed and was not observed this increment. See the linked evidence.

## Acceptance

- [x] Strict bounded schemas for the three read operations; model arguments cannot override root, scope, grant or effect policy.
- [x] Every read is mediated by an explicit per-agent workspace grant and the confined `demi-workspace` capability. Child grants do not inherit; revocation is checked at dispatch and result commit.
- [x] Durable invocation identity differs from provider call identity; results are paired with the exact call ID and fenced by run/generation/grant epoch. Tool failure/panic does not terminate the supervisor.
- [x] Outputs are marked untrusted, bounded and redacted according to current policy. Inspection metadata does not include output content.
- [x] Schema-5 migration rollback and end-to-end failure-isolation/order regressions are covered by deterministic tests.
- [x] Add owner-facing workspace registration and grant/revoke configuration with stable opaque scope identity. Schema-7 immutable descriptors, pinned-identity reconstruction and confirmed standalone CLI commands require an explicit absolute root, never inherit grants and do not enable runtime tools. Public API, restart, replacement/malformed-policy, migration rollback and registered-runtime tests cover this bounded workflow.
- [x] Define safe owner recovery for an interrupted native proposal. Schema-6 closure pairs a fixed `interrupted` error, preserves effect ambiguity, separates owner evidence, fences late output and requires explicit Retry. Store API and confirmed `close-native-call` CLI workflow are tested; no replay or automatic scheduling.
- [x] Decide and implement versioned `.gitignore` behavior before CLI enablement. Policy v2 uses confined, bounded root/nested rules with negation and parent pruning for read/list/search; built-ins/explicit prefixes always win. Public API, policy failure/budget, v1/v2 restart, confirmed CLI descriptor and runtime pairing tests pass. [Dialect, limits and evidence](../research/read-tools.md#versioned-gitignore-policy).
- [ ] Resolve the effective ~4 KiB serialized runtime-result envelope cap under the 12 KiB provider-context budget. Primitive/adapter serialization allows 16 KiB, but the tighter runtime wrapper replaces larger results with a limit error. Decide on bounded pagination or a revised budget before building a coding workflow.
- [ ] Finish the user-facing operational and end-to-end acceptance review; CLI/TUI must remain unexposed until explicit configuration and recovery behavior are ready.

## How to test

Use temporary workspaces and offline providers. Cover allowed read/list/search; malformed and oversized arguments; protected, ignored, outside-root and secret-bearing files; no-grant child denial and explicit owner grant; scope forgery; revocation while waiting for capacity and during an authorized read; cancellation; stable host invocation IDs distinct from provider IDs; exact call/result pairing after reopening the Store; restart/failure ambiguity without replay; bounded capacity across runtime restart; notification ordering; and per-agent isolation on host errors. Confirm provider context and inspection APIs do not leak denied content or native output through metadata.
