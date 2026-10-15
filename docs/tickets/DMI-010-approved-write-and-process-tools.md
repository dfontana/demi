# DMI-010 — Approval-gated file edits and process execution

- **Phase / priority:** 1 MVP safety gate / P0
- **Status:** In progress — approval/preflight and Linux library-only writer validated; writer review is CLEAN for the library-only contract. Parent checks pass (192 workspace / 98 core MSRV tests). No runtime/CLI/model-facing write offer, owner UI or process executor. [Contract, evidence and handoff](../research/approved-effects.md)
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

## Library-only atomic writer initial review checkpoint — 2026-10-15 (historical; superseded)

Implemented `write_approved(&Store, ApprovedDispatch)` with a consumed non-Clone receipt, live grant/run checks, fresh registration/policy/before-state validation, exclusive staged-file fsync, rename and directory fsync before fenced completion. Linux direct-root-child targets only; preflight's 512-byte/nonempty UTF-8 limits remain, with ordinary permissions/ownership only and unsupported metadata rejected. The owner challenged strict CAS as YAGNI; this is ordinary atomic-save with a stale-file check, not a lock framework or protection against final-gap concurrent external edits. No runtime/CLI/model write offer, parked approval or owner UI.

Parent baseline **180** tests; final Rust 1.96.1 fmt/strict workspace Clippy/**191** locked tests/build/PTY and Rust 1.89.0 **98** core tests pass. Independent selector-chosen Sol xhigh reviewed the complete increment against `89dea04c` in **three rounds / two fix rounds**, final **CHANGES_REQUIRED**. Fixed lost late-success evidence after caller drop, deletion of replaced staging names, and unsafe pathname reopening of staged files (parent reproduced FIFO timeout before repair). The final report-only R1 remains: post-staging denial/error drops `Staged` and performs filesystem cleanup on the async executor. [Evidence and limitations](../research/approved-effects.md#writer-validation-and-unresolved-review--2026-10-15).

**Action at that checkpoint (superseded):** move post-staging denial/error cleanup to a blocking worker and add post-stage cancel/revoke coverage. The follow-up below records the fix and clean review. Then implement parked runtime approval/exact result pairing; keep runtime writes disabled until owner UI and integration review. Process execution remains separately gated. DMI-010 stays partial.

## Library-only writer async-cleanup follow-up — 2026-10-15

Sol xhigh (`openai-codex/gpt-6-sol`) implemented the R1 fix. A blocking worker retains `Staged` throughout the stage-ready/commit-authorization handshake. When the post-staging run/grant check fails, the async caller closes authorization and awaits the worker's cleanup; cleanup does not run on the executor. The current-thread deterministic regression exercises both cancellation and grant revocation after staging, with delayed cleanup: independent executor work progresses, the target remains unchanged, the temporary file is eventually removed, and the ledger remains unknown. Sol reports that this regression was demonstrated under a temporary old async-drop path; the parent did not directly observe the pre-fix failure.

Parent inspected the implementation and observed the focused workspace crate's **56 tests**, then all final checks: Rust 1.96.1 fmt/strict Clippy, **192** locked workspace tests/build/Unix PTY smoke, and Rust 1.89.0 **98** core tests. Baseline was **191 workspace tests**. Fresh independent selector-chosen `openai-codex/gpt-6.1-sol` xhigh review against `89dea04c` returned **CLEAN**, one round / zero fix rounds. The earlier three-round/two-fix-round **CHANGES_REQUIRED** writer review is retained above as historical evidence and is superseded by this fix and review.

During validation, one full workspace run failed four unchanged provider loopback tests (fragmented calls/connection reset, Rig request channel closed, and two request-count assertions); the focused 17-test provider rerun passed. The next full run failed unchanged `transport::tests::rejects_wire_over_limit_before_and_after_identity_repair` at `transport.rs:332` (`rejected request must not reach the network`); a focused transport rerun and subsequent full workspace run passed. These failures are undiagnosed; no stability fix is claimed. No live provider/real credentials/macOS execution; unchanged Wasmtime/Rig spikes were not rerun.

This review accepts only the narrow Linux library-only ordinary atomic-save/no-strict-CAS implementation. Direct-child/existing-file and byte/mode/metadata restrictions remain; the final check-to-rename gap is not strict CAS or concurrent-editor exclusion. No runtime/CLI/model-facing write offer, parked approval/result flow, owner UI or process executor is enabled. DMI-010 remains in progress.

**Next bounded action:** design and implement parked durable runtime approval/exact result pairing. First specify and test cancellation, restart recovery, exact proposal/result pairing, and grant/revocation behavior. Keep this unavailable to CLI/model-facing write offers; do not enable runtime writes until owner UI and integration review are complete. Process execution remains a later separately consented capability.

## How to test

Mock approval and process runner in CI. Test changed-argument approval rejection, shell-injection strings passed as data, time/output limits, cancellation, process error, exact diff, path race and effect-ledger crash points. Any real OS-process test must use a disposable temp directory and harmless executable.
