# DMI-010 — Approval-gated file edits and process execution

- **Phase / priority:** 1 MVP safety gate / P0
- **Status:** In progress — core-only parked approval/dispatch/result lifecycle is parent-validated and independently reviewed CLEAN (212 workspace / 118 core MSRV tests). Schema-8 preflight/writer remain separately accepted within their narrow contracts. The subsequent inert typed proposal mapper/revalidation passes 219 workspace / 118 core MSRV tests and independent Sol xhigh review CLEAN. No writer/runtime integration, runtime/CLI/model-facing write offer, owner decision UI or process executor. [Contract, evidence and handoff](../research/approved-effects.md)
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

## Initial schema-8 bounded increment — historical (2026-10-14)

Implemented separate write/process effect grants (never inferred from reads), immutable exact request bytes plus unsafe ledger intent, trusted owner approve/deny, single-winner dispatch and run/grant-fenced intermediate completion. Generic ledger success/start cannot bypass approval-bound IDs. Cancellation, revoke/regrant and recovery preserve ambiguity; late-success evidence blocks contradictory reconciliation. No automatic replay, real writes/processes, typed path/diff/argv validation, parked runtime approval or UI. Trusted Store methods are not authenticated user-consent proof.

Parent observed baseline **162** workspace tests; final Rust 1.96.1 fmt/strict workspace Clippy/**171** tests/build/PTY and Rust 1.89.0 **97** core tests pass. Nine approval fixtures cover exact-byte changes, denial, identity/kind/epoch fences, no child inheritance, malformed/boundary input, single-winner/idempotency, cancellation/late results, recovery and v7→v8 migration rollback/retained data. Independent selector-chosen Sol xhigh review of the complete increment against `47aac8a3` is **CLEAN** (two completed rounds / one fix round). Review R1 fixed an earlier late error masking later success evidence; regression coverage now verifies both observation orders and preserves the reconciliation/Retry block. Full ticket acceptance above remains open.

## Typed inert file-edit preflight increment

Implemented `demi_workspace::file_edit::{preflight, inspect, revalidate}` using saved registration reconstruction and shared versioned path policy. Exact raw before/replacement bytes, target, registration, pinned identity/mode/timestamps and escaped ASCII whole-file diff bind to the persisted schema-8 request. No write, grant/decision check or atomic commit guarantee. Existing nonempty UTF-8 single-link regular files only, 512 bytes per side and full serialized request at most 16 KiB; target/ID at most 128 bytes. No create/delete/empty/non-UTF-8/patch/mode operations. Sensitive owner-only material is never projected to providers.

Parent baseline **171** workspace tests; final Rust 1.96.1 fmt/strict workspace Clippy/**180** tests/build/Unix PTY and Rust 1.89.0 **97** core tests pass. Eight public-API fixtures and one pinned-snapshot race test cover malformed/bounded input, exact diff, raw vs redacted bytes, versioned policy/path denials, changed content/identity/mode/root, coherent changed parameters, persisted/reopened pairing with the inert approval gate and cancellation/revocation. Independent selector-chosen Sol xhigh review against `124a8422` ended **CLEAN** after two reviews / one fix round. R1 aligned preflight/decoding names with core's trimmed-nonempty/Unicode-control field rules; parent observed its regression fail before fixing it. No real credentials/live provider or macOS run; unchanged spikes not rerun. Full ticket acceptance remains open.

## Library-only atomic writer initial review checkpoint — 2026-10-15 (historical; superseded)

Implemented `write_approved(&Store, ApprovedDispatch)` with a consumed non-Clone receipt, live grant/run checks, fresh registration/policy/before-state validation, exclusive staged-file fsync, rename and directory fsync before fenced completion. Linux direct-root-child targets only; preflight's 512-byte/nonempty UTF-8 limits remain, with ordinary permissions/ownership only and unsupported metadata rejected. The owner challenged strict CAS as YAGNI; this is ordinary atomic-save with a stale-file check, not a lock framework or protection against final-gap concurrent external edits. No runtime/CLI/model write offer, parked approval or owner UI.

Parent baseline **180** tests; final Rust 1.96.1 fmt/strict workspace Clippy/**191** locked tests/build/PTY and Rust 1.89.0 **98** core tests pass. Independent selector-chosen Sol xhigh reviewed the complete increment against `89dea04c` in **three rounds / two fix rounds**, final **CHANGES_REQUIRED**. Fixed lost late-success evidence after caller drop, deletion of replaced staging names, and unsafe pathname reopening of staged files (parent reproduced FIFO timeout before repair). The final report-only R1 remains: post-staging denial/error drops `Staged` and performs filesystem cleanup on the async executor. [Evidence and limitations](../research/approved-effects.md#writer-validation-and-unresolved-review--2026-10-15).

**Action at that checkpoint (superseded):** move post-staging denial/error cleanup to a blocking worker and add post-stage cancel/revoke coverage. The follow-up below records the fix and clean review. The later schema-9 increment also implemented and validated inert parking/denial/interrupted closure; the current next action is recorded in the accepted schema-9 checkpoint below. Runtime writes remain disabled, and process execution remains separately gated.

## Library-only writer async-cleanup follow-up — 2026-10-15 (historical base-writer checkpoint)

Sol xhigh (`openai-codex/gpt-6-sol`) implemented the R1 fix. A blocking worker retains `Staged` throughout the stage-ready/commit-authorization handshake. When the post-staging run/grant check fails, the async caller closes authorization and awaits the worker's cleanup; cleanup does not run on the executor. The current-thread deterministic regression exercises both cancellation and grant revocation after staging, with delayed cleanup: independent executor work progresses, the target remains unchanged, the temporary file is eventually removed, and the ledger remains unknown. Sol reports that this regression was demonstrated under a temporary old async-drop path; the parent did not directly observe the pre-fix failure.

Parent inspected the implementation and observed the focused workspace crate's **56 tests**, then all final checks: Rust 1.96.1 fmt/strict Clippy, **192** locked workspace tests/build/Unix PTY smoke, and Rust 1.89.0 **98** core tests. Baseline was **191 workspace tests**. Fresh independent selector-chosen `openai-codex/gpt-6.1-sol` xhigh review against `89dea04c` returned **CLEAN**, one round / zero fix rounds. The earlier three-round/two-fix-round **CHANGES_REQUIRED** writer review is retained above as historical evidence and is superseded by this fix and review.

During validation, one full workspace run failed four unchanged provider loopback tests (fragmented calls/connection reset, Rig request channel closed, and two request-count assertions); the focused 17-test provider rerun passed. The next full run failed unchanged `transport::tests::rejects_wire_over_limit_before_and_after_identity_repair` at `transport.rs:332` (`rejected request must not reach the network`); a focused transport rerun and subsequent full workspace run passed. These failures are undiagnosed; no stability fix is claimed. No live provider/real credentials/macOS execution; unchanged Wasmtime/Rig spikes were not rerun.

This review accepts only the narrow Linux library-only ordinary atomic-save/no-strict-CAS implementation. Direct-child/existing-file and byte/mode/metadata restrictions remain; the final check-to-rename gap is not strict CAS or concurrent-editor exclusion. At this base-writer checkpoint there was no runtime/CLI/model-facing write offer, parked proposal, owner UI or process executor. The subsequent schema-9 increment adds inert parking and denial/interrupted closure only; DMI-010 remains in progress.

## Schema-9 inert parked-proposal increment — 2026-10-15 (accepted checkpoint)

Based on `f0f3402d`, schema 9 adds a core-only durable park/deny/interrupted-closure subset. A single bounded Write proposal can be parked as `waiting_approval`; pending state survives reopen/recovery and does not consume a worker or become runnable. Provider invocation, approval/unsafe-invocation and provider call IDs are independent and correlation is checked. `ApprovalRequest` bytes remain private owner-inspection data outside transcript/events/FTS/provider context, while the original model proposal and arguments remain ordinary potentially sensitive conversation context. Core correlation does not prove that provider arguments semantically map to the exact typed preflight request; that remains trusted-host responsibility.

At this historical checkpoint, the only completion paths were fixed denial pairing (before deferred mail) or explicit interrupted-pair closure with separate bounded evidence. Cancellation and Write-grant mutation fence the park; missing pairs block Retry. The CLI/TUI only render the `waiting_approval` label. There is no approve/resume/dispatch, successful or ambiguous effect-result lifecycle, runtime/model/CLI write offer, owner decision UI or process executor. DMI-010 remains partial.

Parent observed the 192-test workspace baseline and all final checks pass: Rust 1.96.1 fmt, strict workspace Clippy, **201** locked workspace tests, build and Unix PTY smoke; Rust 1.89.0 **107** core tests pass. Nine new core tests were added (seven worker-authored, two parent-authored; parent expanded one worker projection case). Parent integration coverage also checks that the provider-context projection retains the exact call ID but excludes private request bytes, pending-park startup/shutdown with independent-root progress, and native/control/approval collisions plus wrong-run/wrong-provider cases. Schema-8→9 migration and rollback preserve prior data; no schema-8 feature was dropped.

Independent selector-chosen `openai-codex/gpt-6.1-sol` xhigh review against `f0f3402d` returned **CLEAN**, one round / zero fix rounds. No provider/transport intermittency was observed in this increment. Earlier writer-validation provider/transport failures remain historical and undiagnosed; no stability fix is claimed. No credentials, live provider or macOS execution; Wasmtime/Rig spikes were unchanged and not rerun.

**Next action at that checkpoint (now completed):** core-only approve/resume/single-winner execution and exact result lifecycle; evidence follows.

## Core-only parked approval lifecycle — 2026-10-15 (accepted)

jj change `ystrxqsx`, based on `cbfba2c3`, adds exact-request owner approval, explicit capacity-checked single-winner dispatch, live checks, fixed successful call-ID pairing and conservative started-failure handling. Approval alone survives restart as waiting; only explicit dispatch changes running. Distinct non-Clone `ParkedDispatch` cannot be consumed by the existing library writer. Success commits the ledger/run/pair atomically before deferred mail. Unknown outcomes require separate explicit interrupted closure and reconciliation, never replay. Schema remains v9.

Sol xhigh implemented eight public-API fixtures; parent reproduced and fixed a second-approval preparation gap during resumed execution, shared admission/receipt checks, and added three fixtures for child admission, runtime non-dispatch and reconcile-before-closure. Parent observed all **11** focused lifecycle tests, Rust 1.96.1 fmt/strict workspace Clippy/**212** locked workspace tests/build/PTY, and Rust 1.89.0 **118** core tests pass. The unchanged baseline initially failed three provider loopback cases, then passed **201** tests on an unmodified full rerun; no provider stability fix is claimed. [Detailed evidence](../../STATUS.md#core-only-parked-approval-lifecycle--2026-10-15-accepted).

Fresh independent selector-chosen `openai-codex/gpt-6.1-sol` xhigh review of the complete increment against `cbfba2c3`: **CLEAN**, one round / zero fix rounds. No live provider, credentials or macOS execution; unchanged spikes not rerun. This accepts the core-only lifecycle, not the full ticket or runtime writes.

## Inert typed proposal mapping — 2026-10-15 (accepted)

jj change `uqykutpz`, based on `6d0be59e`, adds trusted `file_edit::model::{preflight_proposal, park_proposal, revalidate_parked}`. Host scope/approval ID remain separate from model `path`/`replacement` strings and provider IDs. Strict bounded object parsing, persisted proposal/request correspondence and fresh registered observation are tested without executing a writer, deciding approval or enabling tools. Revalidation remains observation after a fence, not authorization. Public lookup pages precede the parked intent and may scan all earlier history. [Contract](../research/approved-effects.md#trusted-host-typed-file-edit-proposal-mapping-inert-dmi-010-increment).

Sol xhigh implemented five fixtures; parent reproduced/fixed positional-array acceptance at preflight and added two boundary/history/privacy fixtures. Luna max updated behavior docs. Parent baseline **212** workspace tests; final Rust 1.96.1 fmt/strict Clippy/**219** workspace tests/build/PTY and Rust 1.89.0 **118** core tests pass. Independent selector-chosen `openai-codex/gpt-6.1-sol` xhigh review against `6d0be59e`: **CLEAN**, one round / zero fixes. No live provider, credentials, macOS execution or unchanged spike reruns. Historical provider intermittency was not observed or diagnosed. [Evidence](../../STATUS.md#inert-typed-proposal-mapping--2026-10-15-accepted).

**Next bounded action:** separately connect the writer/parked-result lifecycle in a library-only increment; then validate runtime scheduling and owner decision UI/integration gates. Keep ordinary atomic-save/no-strict-CAS limits, runtime writes disabled, processes separately consented, and DMI-010 in progress.

## How to test

Mock approval and process runner in CI. Test changed-argument approval rejection, shell-injection strings passed as data, time/output limits, cancellation, process error, exact diff, path race and effect-ledger crash points. Any real OS-process test must use a disposable temp directory and harmless executable.
