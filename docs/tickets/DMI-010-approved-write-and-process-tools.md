# DMI-010 — Approval-gated file edits and process execution

- **Phase / priority:** 1 MVP safety gate / P0
- **Status:** In progress — schema-8 approval gate and typed registered file-edit preflight validated; no unsafe executor or UI. Current parent checks pass (180 workspace / 97 core MSRV tests); independent Sol xhigh preflight review CLEAN after one fix round. [Contract, evidence and handoff](../research/approved-effects.md)
- **Depends on:** [DMI-004](DMI-004-wasmtime-readonly-spike.md), [DMI-007](DMI-007-effect-ledger-crash-matrix.md), [DMI-008](DMI-008-safe-read-tools.md), [DMI-009](DMI-009-workspace-path-confinement.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md)
- **Design:** [Security](../SECURITY.md), [ADR-0002](../decisions/0002-durability-and-effects.md)

## Deliver

Add explicit file-edit and bounded process tools. Writes present target/diff and require approval; process invocation uses executable plus argv, constrained cwd/environment/output/deadline and a clear approval UI. Do not concatenate model text into a shell command. Unsafe/ambiguous effects flow through DMI-007.

## Acceptance

- A model/tool cannot self-approve, bypass approval through nested calls, or use file-write grant as process/network consent.
- Approval is bound to exact operation, target, parameters and current run/grant; any change requires a new approval.
- Workspace resolver is rechecked at commit/use; writes are atomic where safe and reject special files/symlink escape.
- Process runs with minimal allowlisted environment, bounded output/time, cancellable process group, explicit cwd, and recorded ambiguous outcome. No provider secrets inherited.
- Denied/aborted approval makes no tool effect; post-effect crash is `unknown`/reconciled, never silently rerun.

## Initial bounded increment

Implemented separate write/process effect grants (never inferred from reads), immutable exact request bytes plus unsafe ledger intent, trusted owner approve/deny, single-winner dispatch and run/grant-fenced intermediate completion. Generic ledger success/start cannot bypass approval-bound IDs. Cancellation, revoke/regrant and recovery preserve ambiguity; late-success evidence blocks contradictory reconciliation. No automatic replay, real writes/processes, typed path/diff/argv validation, parked runtime approval or UI. Trusted Store methods are not authenticated user-consent proof.

Parent observed baseline **162** workspace tests; final Rust 1.96.1 fmt/strict workspace Clippy/**171** tests/build/PTY and Rust 1.89.0 **97** core tests pass. Nine approval fixtures cover exact-byte changes, denial, identity/kind/epoch fences, no child inheritance, malformed/boundary input, single-winner/idempotency, cancellation/late results, recovery and v7→v8 migration rollback/retained data. Independent selector-chosen Sol xhigh review of the complete increment against `47aac8a3` is **CLEAN** (two completed rounds / one fix round). Review R1 fixed an earlier late error masking later success evidence; regression coverage now verifies both observation orders and preserves the reconciliation/Retry block. Full ticket acceptance above remains open.

## Typed inert file-edit preflight increment

Implemented `demi_workspace::file_edit::{preflight, inspect, revalidate}` using saved registration reconstruction and shared versioned path policy. Exact raw before/replacement bytes, target, registration, pinned identity/mode/timestamps and escaped ASCII whole-file diff bind to the persisted schema-8 request. No write, grant/decision check or atomic commit guarantee. Existing nonempty UTF-8 single-link regular files only, 512 bytes per side and full serialized request at most 16 KiB; target/ID at most 128 bytes. No create/delete/empty/non-UTF-8/patch/mode operations. Sensitive owner-only material is never projected to providers.

Parent baseline **171** workspace tests; final Rust 1.96.1 fmt/strict workspace Clippy/**180** tests/build/Unix PTY and Rust 1.89.0 **97** core tests pass. Eight public-API fixtures and one pinned-snapshot race test cover malformed/bounded input, exact diff, raw vs redacted bytes, versioned policy/path denials, changed content/identity/mode/root, coherent changed parameters, persisted/reopened pairing with the inert approval gate and cancellation/revocation. Independent selector-chosen Sol xhigh review against `124a8422` ended **CLEAN** after two reviews / one fix round. R1 aligned preflight/decoding names with core's trimmed-nonempty/Unicode-control field rules; parent observed its regression fail before fixing it. No real credentials/live provider or macOS run; unchanged spikes not rerun. Full ticket acceptance remains open.

**Next:** separately audited library-only confined atomic writer for existing-file replacement, consuming a single winning approved receipt and revalidating path/policy/identity/before-state at commit. Test moved parents/destinations, competing replacement, staging cleanup, mode/durability and ambiguous post-effect failures in disposable fixtures. Then add parked runtime approval/exact result pairing and owner-confirmed UI before enabling writes. Process execution remains separately gated. See [handoff](../research/approved-effects.md).

## How to test

Mock approval and process runner in CI. Test changed-argument approval rejection, shell-injection strings passed as data, time/output limits, cancellation, process error, exact diff, path race and effect-ledger crash points. Any real OS-process test must use a disposable temp directory and harmless executable.
