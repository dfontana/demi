# DMI-044 — Retire legacy approval, Write, and Process execution

- **Phase / priority:** Phase 1 implementation cleanup / P1
- **Status:** Planned — documentation only; implementation is not authorized by creating this ticket.
- **Depends on:** [DMI-035](done/DMI-035-native-file-tools.md) (replacement file tools), [DMI-036](done/DMI-036-unix-shell-and-output-artifacts.md) (replacement shell), [DMI-039](done/DMI-039-interruption-recovery-ui.md) (current recovery), [DMI-042](done/DMI-042-tui-first-cli-retirement.md) (public legacy CLI removed), [DMI-043](DMI-043-codex-subscription-authentication.md) (**completion required** before touching its in-progress provider/TUI work)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Goal and boundary

Remove the retired grant/approval-bound file writer and pinned-executable Process execution stack, including its trusted-library runtime entry points. DMI-042 retired the public CLI, not this implementation. The current product instead uses `Runtime::start_with_native_policy`, `OrdinaryNativeHost`, `NativeFileHost`, and `ShellHost` under ordinary OS-user authority. Do not preserve the old APIs as hidden administration, compatibility wrappers, or alternate execution paths.

This is a bounded deletion/refactoring ticket, not another native-tool redesign or DMI-015 acceptance. Wait for DMI-043 completion and separate implementation authorization; its current source handoff/validation-pending state does not satisfy this dependency. No credential inspection, live-provider use, real user data, or backlog advancement is authorized here. The combined DMI-044/045 saving of roughly 4,300 production lines is a planning estimate, not a guaranteed result or deletion quota.

## Bounded contract and verified source targets

These names describe existing source, not proposed new APIs. Recheck callers on the accepted implementation base.

- **Legacy filesystem adapter:** retire `crates/demi-workspace/src/file_edit.rs` and `file_edit/model.rs`: `FileReplacement`, `preflight`, `inspect`, `revalidate`, `ApprovedFileWriteHost`, `write_approved`, `write_parked`, and `FileWriteProposalHost`. Remove their staging/receipt adapters and legacy-only test modules, not the separate ordinary save implementation in `native_files.rs`.
- **Legacy Process adapter:** retire `crates/demi-workspace/src/process.rs`, `process/model.rs`, and `process/linux.rs`: `ProcessPolicyV1`, policy loading/validation, exact-request review/preflight, `NativeProcessProposalHost`, and `ApprovedNativeProcessHost`. This is the literal-argv/pinned-ELF/fixed-environment/approval executor, **not** `shell.rs` or managed jj's shell runner. Remove its model proposal and private three-acknowledgment machinery where still present; do not recreate it for shell.
- **Runtime entry points:** in `crates/demi-core/src/runtime.rs`, remove `start_with_approved_writes`, `start_write_dispatch`, `start_with_write_proposals`, `start_with_tools_and_write_proposals`, `start_with_process_proposals`, `start_process_dispatch`, `dispatch_approved_write`, and `dispatch_approved_process`. Retire `ApprovedWriteHost`, `WriteProposalHost`, `WriteProposalAdvertisement`, `ApprovalProposalHost`, `ApprovalProposalAdvertisement`, `WriteHostAdapter`, `RegisteredApprovalProposalHost`, and `EffectHost` and their exports in `crates/demi-core/src/lib.rs`.
- **Runtime branches:** remove `WriteCommand`, `ActiveWrite`, `dispatch_effect`, `admit_write`, `finish_joined_effect`, `finish_write`, the approval `Proposal` worker stage/result, Write/Process worker results, effect command queue and Process-only fence-monitor interval. Simplify `start_inner`, `start_all`, `supervise`, `reconcile_and_schedule`, and `handle_join` accordingly. `ProposalRoutes` currently also contains the live ordinary-native route: remove its Write/Process members and lookup/advertisement branches, **not** its `NativeRoute` behavior or retained native/task/context stages.
- **Core approval APIs:** retire `crates/demi-core/src/store/approval.rs` and `store/approval_calls.rs` and their reexports: effect grants/decisions, `ApprovalRequest`, `ApprovedDispatch`, `ParkedDispatch`, `ApprovalProposal`/`WriteProposal`, prepare/approve/start/deny/close/complete/fail parked effects, and proposal admission/parking. Retire the legacy protocol in `crates/demi-core/src/process.rs` and its exports when its callers are removed. In `provider.rs`, remove only the special Process proposal/result envelope allowance; preserve generic ordinary-native and control-pair validation.
- **Shared Store references:** remove approval-specific guards, collision-query arms, outstanding-call checks, schema initialization and `WaitingApproval` handling only after updating every remaining consumer in `store.rs`, `store/ledger.rs`, `store/native.rs`, `store/native_policy.rs`, `store/delegation.rs`, `store/context.rs`, `store/compaction.rs`, `store/conversation.rs`, and frontend status rendering. Preserve equivalent checks for live native/control calls and unresolved invocations. Do not remove the shared invocation ledger to eliminate an approval reference.
- **Staged startup/registration cleanup:** in `crates/demi-workspace/src/startup.rs`, remove `PreparedProcessStartup`, `prepare_with_process`, and Write/Process imports, selection fields, reconstruction and host construction; strip the effect selections from `prepare`/`PreparedStartup`/`prepare_internal`. In `registration.rs`, remove `grant_write` and `grant_process`. Leave a minimal read-only preparation/registration route compiling until DMI-045 removes it. This ticket must not depend on DMI-045 landing first or keep inert effect parameters as compatibility shims.
- Remove dead module declarations/imports and only dependencies/features proven exclusive to these retired paths. Update current implementation descriptions without rewriting historical acceptance evidence or claiming that previously shipped APIs were never implemented.

## Mechanisms that must remain

- `Runtime::start_with_native_policy`, `NativeTaskHost`, `NativeRun`, `NativeToolDispatch`, host-owned `RunAuthority`, and exact run/generation/task/branch fences. Preserve `NativeToolResult`, `NativeToolError`, and shared output limits in `demi-core/src/native.rs`; current file, shell, resources, and managed-jj hosts use them despite that module's legacy heading.
- Retained/joined `ContextPreparation`, `TaskPreparation`, and `NativeTask` stages, supervisor ownership through drain, foreground capacity, and cancellation before publication. **`temp.effect_worker_holds` is live ordinary-native machinery:** `store/native_policy.rs` uses it for tool and task-preparation ownership; tasks, branch activation, recovery, and managed jj consult it. The legacy effect-map removal does not authorize deleting these holds or replacing join proof with elapsed time.
- `native_calls`, ordinary-native late observations and bounded exact result pairs; provider intent/usage/error metadata; immutable task results, ordered child mail and deferred input; FTS/search and source-bound summaries. Keep `store/native.rs::result` and `ready`, which the ordinary-native policy calls. DMI-045 owns its grant-bound read branches.
- `native_files.rs`, `shell.rs`, `native_tools.rs`, `task_execution.rs`, and `managed_jj.rs`, including stale-edit/save checks, exact assigned cwd, private capture identity checks, descriptor hygiene, process-group termination/join, managed-jj leases and unverified validation evidence. No new shell allowlist, fixed environment, implicit timeout, log-size cap, or per-operation approval.
- Current Stop/new linked Retry/agent investigation and explicitly confirmed alternate-directory recovery. Old Unknown effects/leases and known outcomes remain observations, not automatic retry authorization. Missing ephemeral logs do not change known outcomes.

## Storage and restart boundary

The inspected source accepts only empty version-0 initialization or current `user_version=11`; its historical numbered initialization blocks do not provide an accepted old-format migration path. Do not turn this cleanup into one.

Decide and document the supported format before changing persistent layout. If removing approval tables/columns makes existing version-11 state unsupported, use an explicit new format and reject the older format **before persistent initialization or journal-mode changes**. Do not reuse the same version for incompatible layouts, convert old approvals/grants into native authority, drop tables in an existing unsupported database, or automatically delete/reset the database, workspaces, artifacts, or files. Retaining inert storage temporarily is preferable to unsafe partial conversion; it does not justify retaining the removed execution APIs.

For the format this ticket writes, same-format reopen must preserve original history, task/model/cwd pins, known outcomes and uncertain observations and start paused without provider/tool/maintenance execution. Explicit Retry is a new linked attempt; it does not reset/replay the old invocation or require manual call-pair repair. DMI-045 must build on this format decision, not require a reverse migration.

## Deterministic acceptance evidence

Use disposable databases, directories, fixture providers and owned subprocess helpers only. Inventory deleted tests separately from **PORT** safety coverage; a smaller test count is not evidence that safety no longer matters.

| Treatment | Existing tests / required evidence |
|---|---|
| **DELETE legacy-only contracts** | `crates/demi-core/tests/{approval,approval_calls,approval_lifecycle,approved_write_runtime,write_dispatch_runtime,write_proposals,read_write_proposals,process}.rs`; `crates/demi-workspace/tests/{file_edit,file_edit_model,file_edit_proposals,file_edit_parked_writer,file_edit_runtime,write_grants}.rs`; `src/file_edit_{writer,runtime,subprocess}_tests.rs` and `src/process/tests.rs` in `demi-workspace`. Delete exact approvals, grant epochs, pinned-ELF policies, 512-byte writer limits and provider-free dispatch assertions, rather than porting those obsolete policies. |
| **PORT ordering and single dispatch** | From `explicit_exact_start_pairs_original_call_before_mail_and_follow_up`, `restart_after_start_is_unknown_never_dispatched_twice`, and legacy proposal/dispatch tests: exercise current native file/shell dispatch, exact assistant-call/result identity, collision denial, result-before-deferred-input/child-mail ordering, no duplicate effect, and receipt-as-acceptance. Preserve existing ordinary-native tests in `crates/demi-core/tests/native_policy.rs` and `crates/demi-workspace/tests/native_files.rs`; add missing equivalents before removing old coverage. |
| **PORT retained ownership/failure paths** | From legacy dropped-caller/shutdown/capacity/panic/late-success tests, including Process result-transaction failure and writer post-stage cleanup: prove native host work and directory/context preparation retain slots and the Store/supervisor lease until join, late work cannot publish a pair/wakeup, observed effects survive publication/fence failure, and unrelated foreground work progresses. Retain `runtime_native_result_transaction_failure_retains_observation_and_releases_joined_capacity` and `runtime_shutdown_failed_durable_fence_never_publishes_joined_native_output`. |
| **PORT crash/restart safety** | Replace approval-specific reopen fixtures and the legacy writer/Process crash-stage harness with current native-path boundaries where absent: intent-before-start vs possible dispatch, restart Unknown, no startup replay/scavenging, explicit linked recovery retaining original evidence. Preserve `guided_recovery.rs`, `recovery_managed.rs`, `stop_continuation.rs`, and native-policy same-version reopen coverage; do not require old-schema conversion or manual closure. |
| **KEEP current adapter safety** | Run ordinary file stale/nonregular/staging/error tests and shell's `unrelated_non_cloexec_descriptors_are_closed_in_child`, `replaced_regular_artifacts_are_not_reported_as_captured_and_preserve_observed_exit`, `capture_write_failure_is_reported_while_the_pipe_is_fully_drained`, and `dropping_the_host_worker_requests_cancel_and_joins_everything`. Preserve inherited synthetic environment, omitted-vs-explicit timeout, unbounded private logs/bounded excerpts, observed exit and missing-artifact behavior. |
| **PORT mixed fixtures; KEEP rejection** | `native_policy.rs::selecting_native_policy_never_promotes_saved_grants_or_pending_approved_calls` currently constructs legacy state through removed APIs: replace that setup with inert storage/rejection fixtures, not a test-only production compatibility adapter. Preserve `storage_format.rs`, `migration_ledger.rs`, `migration_provider.rs`, CLI `launch.rs` rejection/no-deletion assertions and same-supported-format reopen, updating actual format numbers only if changed. Split `startup.rs` tests: obsolete Write/Process cases go here; surviving read cases remain for DMI-045. |

Acceptance requires:

1. No executable legacy approval/Write/Process adapter, proposal advertisement, public reexport or runtime dispatch entry point remains; a source/caller inventory explains any deliberately retained storage.
2. Ordinary file/shell execution, role restrictions, exact cwd/model/task provenance, durable intent/outcome, bounded truthful results and result fences remain unchanged. Retained cleanup/preparation cannot be detached or release capacity early.
3. Same-supported-format restart and current guided recovery pass; unsupported old state is rejected intact without conversion/deletion or approval promotion. No ambiguous effect is blindly replayed.
4. The read-only legacy slice still compiles pending DMI-045; current resources, tasks, managed jj, branches, compaction, TUI launch and accepted DMI-043 subscription/API-key/default-scripted separation remain working. Linux/macOS only; unsupported macOS capabilities stay fail-closed, with no parity claim.
5. Record deleted tests, ported/retained invariants, actual validation results, limitations and explicit next action at implementation handoff. That handoff does not accept DMI-015 or authorize its integrated test.

Run and record all six project checks on the resulting implementation (not required or claimed by this planning change):

```sh
cargo +1.96.1 fmt --all -- --check
cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings
cargo +1.96.1 test --workspace --locked
cargo +1.96.1 build --workspace --locked
python3 scripts/smoke_tui.py
cargo +1.89.0 test -p demi-core --locked
```

## Next action — not implementation authorization

Wait for recorded DMI-043 completion, then obtain separate authorization for DMI-044. On that accepted base, confirm the caller/test inventory and supported-format decision before deletion. DMI-045 is the subsequent cleanup, not a prerequisite or parallel dependency.

## Non-goals

No new file/shell UX, old CLI/API/config/database compatibility, migration/conversion, automatic data deletion, approval-to-native authorization bridge, guest/MCP/RPC authority change, sandbox/CAS/rollback/exactly-once claim, macOS parity implementation, Windows support, live credentials/provider validation, or DMI-015/MVP/Self-host acceptance. DMI-045 follows this ticket; this ticket does not depend on it.
