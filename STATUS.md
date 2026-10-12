# Demi — project ledger

## Pickup in one minute

**Phase 0 complete: scripted durable foundation. Not yet a usable coding agent.**

Next: **[DMI-006 verified provider integration](docs/tickets/DMI-006-verified-streaming-provider.md)**. DMI-007's invocation ledger is implemented, reviewed and validated. The Wasmtime and Rig feasibility gates now pass in standalone workspaces; neither is a production dependency yet. The shared spike toolchain is Rust 1.96.1; current core/application MSRV stays 1.89.

Also ready: [DMI-009 path confinement](docs/tickets/DMI-009-workspace-path-confinement.md), [DMI-011 scheduler/authorization/delegation](docs/tickets/DMI-011-bounded-scheduler-mail-acl.md). Follow the [30-ticket roadmap](docs/ROADMAP.md); do not skip safety gates to rush real tools.

## Delivered in bootstrap

- Rust workspace: `demi-core` (model/store/runtime), `demi-cli` (headless and Ratatui clients).
- SQLite WAL/FULL durability, schema version gate, FTS5 literal-phrase search scoped to a root, idempotent commands, mailbox/transcript/audit events committed together.
- Bounded native async provider tasks, serialized turns per agent, reserved root slot, per-Store supervisor ownership, cooperative cancellation, stale-result fencing.
- Child completion notifications, human input waits, steering at a subsequent boundary, subtree cancellation, conservative interruption/retry.
- Real interactive agent navigation, transcript scrolling/follow, input/error preservation, terminal restoration, CLI inspection.
- Architecture/security documents, four ADRs, Pi extension inventory, 30 dependency-linked tickets, local contributor instructions and CI definition.

[DMI-001](docs/tickets/DMI-001-scripted-durable-kernel.md), [DMI-002](docs/tickets/DMI-002-scripted-ratatui-control.md), and [DMI-003](docs/tickets/DMI-003-foundation-validation.md) are done within their scripted scope. DMI-004/005 are also done as isolated experiments. DMI-007 is done with provider-turn ledger integration and operator commands; other tickets remain planned.

## MVP gate evidence — 2026-10-12

- **DMI-004:** Wasmtime 49.0.2, typed versioned WIT, fixture-only grant, no WASI. Nine tests cover import/ABI/malformed-byte rejection, memory/table caps, fuel, noncooperative guest deadlines/cancellation, and async host wait cancellation. Rust 1.96.1 fmt, strict Clippy, build, tests pass. [Evidence and limitations](docs/research/wasmtime-spike.md).
- **DMI-005:** Rig 0.44.0 low-level OpenAI Chat API passes seven loopback tests: fragmented text/tool arguments, stable tool IDs/results, usage, structured/truncated stream errors, cancellation/deadline, and no hidden retry/agent loop. Caller owns intent and commit. [Evidence](docs/research/rig-spike.md).
- Review fixed a false-positive disconnect assertion (closed oneshot channel is not proof of HTTP disconnect), added final-error retention tests, ABI-version rejection and table limits. Both spike suites also passed three repeated reviewer runs and parent validation. CI now runs them separately.
- **Decision:** prefer low-level Rig reuse for DMI-006 rather than reimplement its wire protocol. Its higher MSRV requires an explicit future adapter/application build decision; do not raise the current core silently. Wasmtime remains only a read-only proof, not approval for unsafe tools.

## Invocation ledger evidence — 2026-10-12

- Schema v1→v2 preserves transcripts/FTS and rejects unsupported versions; migration failure rolls back atomically.
- Every scripted provider call commits intent and wins dispatch before invocation. Outcome + transcript/mail/FTS commit together. Intermediate effects can complete without ending the turn.
- Recovery/cancel distinguishes never-started intent from ambiguous started effects. No automatic replay. Unknown unsafe/reconcilable effects block retry; provider retry explicitly acknowledges possible duplicate cost.
- Recipient keys are bound to non-secret operation metadata/fingerprint, with linked unknown retries only. Fingerprints are host assertions, not cryptographically verified authority.
- `effects`, `recover`, and confirmed `resolve-effect` commands expose bounded JSONL inspection and audited operator resolution. Read-only inspection does not silently recover/mutate run state.
- Independent review fixed untracked claims on dispatch preparation failure, late-result/reconciliation conflicts, and recipient-key reuse holes. Parent validated **42 workspace tests** on Rust 1.89 and 1.99, strict Clippy/fmt, build, and real PTY smoke. [Crash matrix and limits](docs/research/effect-ledger.md).

## Foundation validation evidence — 2026-10-12, Linux x86_64

Observed locally (CI workflow added, not remotely executed):

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | Pass |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Pass on Rust 1.99 |
| `cargo test --workspace --locked` | Pass: 26 tests, including two subprocess helper entry points |
| `cargo +1.89.0 test --workspace --locked` | Pass; declared MSRV verified |
| `cargo build --workspace --locked` | Pass |
| `python3 scripts/smoke_tui.py` | Pass on a real Unix PTY; five consecutive final runs |

Tests exercise duplicate/conflicting command IDs, concurrent claims, same-root mail isolation, frozen steering input, atomic child notification, wait/resume, subtree fencing, worker limits and reserved root responsiveness, provider panic/error/oversize output, separate concurrent Stores, lock contention in another process, lock retention during abandoned queued writes, future-schema rejection, restart with explicit retry, search/Unicode, CLI round trip, and narrow/long TUI rendering.

The PTY scenario sends real keys to spawn a child, answer its input request while independently using the root, steer/cancel it, kill the process with **SIGKILL during a persisted running turn**, restart into `needs_attention`, explicitly retry, then verify terminal restoration on `/quit` and **SIGTERM**. No credentials or real model calls were used. No performance benchmark or production crash-safety claim yet.

## Review outcomes

Sol reviewed/fixed the kernel; Luna handled bounded CLI/docs work and follow-up. Fixed process-global supervisor exclusion, lock release before queued SQLite writes completed, unsafe FTS query interpretation, waiting-input event mismatch, offscreen selection/input/replies, lost prompts on command errors, and hidden shutdown errors. Added signal handling and process-level PTY recovery checks during integration. Repeated PTY testing caught a first-frame SIGTERM registration race; registering handlers synchronously before raw mode fixed it, followed by five passing runs.

## Known limits / do not build assumptions on these

- **Scripted provider only.** No real model, tool execution, Wasmtime host, authenticated principals, or model-directed delegation. The root does not yet delegate work automatically. One root turn can still wait on its provider; reserved capacity protects against children, not a stalled root request.
- Native Store lifecycle/worker methods are trusted APIs. A caller can still manually invoke `recover` while running; these must not be exposed to guests/RPC. `source_id` is caller-supplied, not identity. DMI-011/014 must enforce authorization.
- Completed child mail is durable but does not automatically wake a parent. Explicit awaited-child wakeup, sibling communication policy, quotas/fairness, and delegation-first behavior are DMI-011.
- Full transcript and mailbox reads are currently unpaginated; snapshots are polled; scheduler scans all agents. Claims freeze current text, but provider-ready causal projections/provenance, context budgets, compaction, and retention remain DMI-012/014. Do not send this naive projection to an LLM unchanged.
- File locks are cooperative and canonical-path based, not protection against hard-link aliases, hostile path replacement, or other SQLite clients bypassing Demi. Dropping a Store can leave the lock briefly held while the worker drains. Use trusted local paths; close the TUI before CLI inspection.
- Ledger metadata and reconciliation are trusted-native/operator assertions, not authenticated authority or proof of a recipient's behavior. Interrupted provider work always needs explicit retry, which may duplicate future provider cost. Generation fencing prevents stale DB commits; it does not undo external effects. No real workspace effects exist yet.
- Cancellation aborts cooperative async tasks; it cannot stop arbitrary blocking native code. Wasmtime limits/epochs and host I/O deadlines are future requirements. SIGKILL cannot restore terminal modes; `reset` may be needed after killing a real terminal session.
- UI editor is deliberately primitive (Unicode scalar append/backspace); no Helix, clipboard, multi-line editing, full grapheme semantics, themes or extension system yet. Only the active root's tree is shown; historical roots remain inspectable through CLI.
- Tests verified on Linux only. Backup/restore, schema upgrades beyond v2, security file permissions, other platforms, release packaging, dependency audit and numeric performance baselines remain outstanding. Licensing is undecided before public distribution.

## Working agreements

Read `AGENTS.md`. Use jj, keep unrelated changes in separate revisions, assign disjoint files or workspaces to parallel agents, and update this ledger plus ticket statuses after observed validation. Preserve the tiny kernel boundary. Prefer existing crates for infrastructure and spend design effort on durability, control, and extension contracts.
