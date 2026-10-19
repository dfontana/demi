<a id="candidate-status-and-next-gates"></a>
<a id="accepted-process-library-implementation-2026-10-18"></a>
# DMI-010 Process library implementation — accepted (2026-10-18)

**Legacy implementation evidence.** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) supersedes the native policy/implementation prerequisites in this handoff, not its observed results. Grant/approval/closure, fixed environment/argv, mandatory deadline and capped-capture behavior below is still shipped, not the target shell. The target uses ordinary Unix text, optional seconds/no omitted deadline, fully inherited environment, uncapped private temporary full logs and durable bounded excerpts/outcomes; cancellation is not rollback. No ambient native authority is generalized to guests/RPC/extensions/MCP. Retain intent, known observations, ordering and fences; reopen paused, and explicit user Retry creates a new linked attempt preserving old uncertainty rather than requiring manual evidence repair or blindly replaying. DMI-031–042 and rebaselined DMI-015 track replacement, not a live manual smoke authorized by this cleanup.

**Status: accepted within the bounded trusted-library scope.** The core/native implementation in revision `qpylmzxk`, based on `7b9c4666`, passed fresh independent Sol xhigh report-only review **CLEAN in round 3** after two corrective review rounds, plus parent-observed integrated validation. This handoff records implementation evidence and limits; the [Process execution contract](process-execution.md) remains the original accepted design/legacy implementation reference, subject to ADR-0005. Acceptance covers library APIs, not DMI-010 completion or product Process availability.

## Accepted library boundary

The host-neutral Process API in [`demi-core`](../../crates/demi-core/src/process.rs) supplies strict `ProcessArguments`, bounded typed `ProcessObservation`/termination, result validation/rendering, cooperative `ProcessStop`, kind-aware approval lifecycle and runtime integration. `Runtime::start_with_process_proposals` installs proposal routing only; `Runtime::start_process_dispatch` is provider-free and starts no recovery or ready-agent scheduling; `dispatch_approved_process` accepts an exact separately approved request. `ProcessCompletionFailure` is a fixed-diagnostic typed disposition for a completely observed execution that must be fenced and retained as evidence, never published as a result. Existing Write APIs remain compatible; application schema stays at 10, with no new durable ledger or migration.

The native adapter is in [`demi-workspace/src/process.rs`](../../crates/demi-workspace/src/process.rs), [`process/model.rs`](../../crates/demi-workspace/src/process/model.rs), and the Linux backend [`process/linux.rs`](../../crates/demi-workspace/src/process/linux.rs). It provides strict policy loading/validation, canonical private approval request inspection, registered-root and executable revalidation, an explicitly advertised proposal host, and a borrowed-receipt execution host. `registration::grant_process` is a library eligibility API; `startup::prepare_with_process` validates the selected scope and Process policy before provider construction. The core Store/runtime also keeps a connection-local SQLite TEMP hold for retained effect workers so a fenced-but-unjoined worker continues to count against Store-global and per-parent admission until joined. This is ephemeral admission state, not a schema bump, durable ledger, public API, or replay queue.

Execution is Linux-only and fails closed on macOS. It uses a pinned registered-root cwd and pinned allowlisted ELF executable, fixed nine-variable environment, literal argv, null stdin, bounded stdout/stderr capture, deadline and joined process-group cleanup. The terminal `pre_exec` callback calls `execveat` on the pinned fd and returns the OS error on failure; it does not fall through to `execvp`/a shell. Each stream retains up to 4096 captured head/tail bytes; combined output over 1 MiB stops the run, and serialized result bounds are 16 KiB data / 36 KiB message. These are bounded execution behaviors, not isolation guarantees.

**Not present in this accepted library increment:** product CLI/TUI Process flags or dispatch, a CLI Process-grant command, a private owner review/consent prompt, or a product follow-up workflow. The exact request contains the fixed ambient-authority, unrestricted-network, and provider-output terms, but this library implementation does not obtain their acknowledgment. A Process grant, proposal, or trusted Store approval call is not proof of those acknowledgments or authenticated human presence. The adapter is unsandboxed: same-user filesystem and network authority remain, children may escape the process group, supervisor crashes may orphan processes, and joined cleanup can block. No product activation, sandbox, or macOS execution is claimed by this accepted library scope. The later accepted bounded Linux CLI/TUI product path is documented separately in [process-product.md](process-product.md) and [current project acceptance](../../STATUS.md#process-product-and-offline-mvp-acceptance); it does not change this library acceptance or the original legacy contract.

## Initial worker-reported package evidence (historical candidate checks)

| Scope | Reported result | Boundary |
|---|---|---|
| `demi-core` | Rust 1.96.1 and 1.89.0 package tests: **217 passed** on each; package fmt and Rust 1.96.1 strict all-target Clippy passed. The new 28-test Process suite passed 20 default-parallel repetitions (**560 checks**). | Worker-reported, not the parent’s final integrated gate. Rust 1.89.0 Clippy was attempted but `cargo-clippy` is absent; no installation/network action was taken. |
| `demi-workspace` | Rust 1.96.1 package tests: **114 passed, 10 ignored**; package fmt, strict all-target Clippy, and standalone package build passed after explicitly enabling the required rustix `std`, `process`, and `event` features. Linux syscall support reuses the already-locked `libc` crate. | Package-only; not a full-workspace result. The ignored tests are eight private helper entry points, the private supervisor, and the explicit-toolchain Cargo fixture. |
| Focused native repetition | 20 default-parallel repetitions of the 15-test native Process suite, plus 20 explicit repetitions of the offline Cargo composition fixture: **40 suite runs / 320 checks**. | The Cargo fixture used an explicitly selected actual Rust 1.96.1 toolchain and blank fixture `HOME`/`CARGO_HOME`, with `--offline --locked`; it is not a live provider or network test. |
| Crash boundaries | Seven real supervisor `SIGKILL` cases cover before park, Pending, Approved, durable Started/before spawn, spawned/exec marker, internal exit before finalization, and committed before owner output. Reopen/recovery asserts exact state and no replay. | Isolated fixtures; these do not constitute the complete accepted-contract fault matrix. |

The native fixtures also exercise strict policy/request validation, literal arguments and exact environment, symlink/special/script/privileged/changed executable rejection, pinned cwd/executable replacement races, pipe draining/output bounds, timeout and TERM/KILL cleanup, grant/cancel/shutdown fencing, joined panic/error cleanup, and genuine offline proposal-to-native-dispatch composition. See [`demi-core/tests/process.rs`](../../crates/demi-core/tests/process.rs) and [`demi-workspace/src/process/tests.rs`](../../crates/demi-workspace/src/process/tests.rs).

## Round-1 corrections and fixer-observed evidence

### Reproduced before production edits

- **R1 — lost known execution:** the new core regression uses a real SQLite `BEFORE INSERT ON messages` trigger rejecting `tool_result`. A completely observed host result left Unknown with **no execution evidence** after the result transaction failed. The expanded native private-monitor-fault fixture independently reproduced Unknown with **no evidence** after joined termination/EOF/reap. Both meaningful pre-fix runs failed their fixed-evidence assertion. Logs: `/tmp/process-r1-core-prefix.log`, `/tmp/process-r1-native-prefix.log`.
- **R2 — positional arrays:** `["/owner/tool",[],1]` passed `ProcessArguments::parse`; the fully populated positional result envelope passed `valid_result`. New regressions failed before parser edits. The finished fixtures reject populated arrays at the argument, envelope, data, stdout, stderr and termination boundaries, including the large exact-call `valid_context` route; equivalent objects remain valid. Logs: `/tmp/process-r2-args-prefix.log`, `/tmp/process-r2-result-prefix.log`.

Initial regression setup needed a closure error-type annotation and retained supervisor fixture directory before these meaningful runs; these were fixture setup errors, not additional production findings.

### Actual API and implementation changes

- For the round-1 R1 correction, `demi_core::process::ProcessCompletionFailure::new(ProcessObservation) -> anyhow::Result<Self>` was the only added public API. It validates the bounded observation, keeps it private, and implements **fixed Display and Debug with no error source**. `ApprovedProcessHost::execute` retains its existing `anyhow::Result<ProcessObservation>` signature. A trusted host returns this typed error only when infrastructure has failed despite completely observed execution; this is a **fence-only disposition**, never a model-selected outcome or permission to publish.
- Native monitor failure preserves a successful joined observation in that typed error. The outer native sanitizer preserves only this explicit type and converts all other errors to the existing fixed denial. `ProcessStop` authority and native cleanup ownership are unchanged.
- Runtime recognizes only the explicit typed failure, fences first, then invokes the existing evidence-only completion path. For a failed result transaction it retains the original validated observation, passes a clone to the first transaction, fences, and submits the retained original only after that fence. It does **not** retry result publication. Existing ledger `late successful` protection records the fixed `late successful process observation after fence; execution observed, not command success` evidence; this includes nonzero and timeout execution. No second ledger, raw-output evidence, new result pair or wakeup is introduced. Existing Write finalization is unchanged.
- A small map-only Serde helper enforces object shape without a `Value` round-trip, retaining duplicate/escaped-duplicate and unknown-field rejection. Both the bounded model parser and public `ProcessArguments` deserialization require objects. Generic deserialization enforces shape/fields; callers still use `parse`/`validate` for semantic and byte bounds. Result validation separately requires object envelope/data and map-only termination/stream values; serialized result limits remain unchanged.

New/expanded regressions cover exit 0, exit 17 and timeout after the real SQL result-transaction fault; the native private monitor error after complete cleanup; Unknown/needs_attention with fixed evidence; both contradictory NotStarted/Failed reconciliation denials; unchanged transcript/pending mail, absent result/raw-output FTS/events, and (in the SQL fixture) no claimed root mail consumption. Additional tests reject invalid typed-failure construction, check fixed diagnostic formatting, and show identical arbitrary error text cannot impersonate the typed disposition. The earlier monotonic late-error/late-execution tests remain passing.

### Post-fix validation (fixer observed, Linux)

| Check | Result |
|---|---|
| Rust 1.96.1 `fmt --all -- --check` | Pass |
| Rust 1.96.1 strict locked workspace/all-target Clippy | Pass |
| Rust 1.96.1 locked workspace tests | **473 passed, 10 ignored** |
| Rust 1.96.1 locked workspace build | Pass |
| Unix PTY smoke | Pass |
| Rust 1.89.0 locked `demi-core` tests | **222 passed** |
| 20 default-parallel repetitions each: core `--test process`, native `--lib process::`, explicit offline Cargo fixture | **60 suite runs / 980 checks**: core 33 × 20 = 660; native 15 × 20 = 300; Cargo 1 × 20 = 20 |

The native `process::` filter here includes the Linux child-guard test as well as 14 nonignored adapter fixtures; its other 10 entries are ignored helper/supervisor/Cargo entry points. Cargo was additionally run explicitly with `--ignored --exact` and `DEMI_PROCESS_TEST_TOOLCHAIN=/home/koss/.rustup/toolchains/1.96.1-x86_64-unknown-linux-gnu/bin`; its temporary project uses blank fixture HOME/CARGO_HOME and `--offline --locked`. Final validation/repetition had no failures. Logs: `/tmp/process-round1-{fmt,clippy,workspace,build,pty,msrv}.log` and `/tmp/process-round1-repeat/{core,native,cargo}-1.log` through `-20.log`.

The parent-provided **pre-fix** result remains historical: 468 workspace / 217 core tests, fmt, strict Clippy, build and PTY passed. Its repetitions were core 28 + native-filter 14 + explicit Cargo 1, each × 20 = **60 suites / 860 checks**, not 880; the child-guard test was outside that filter but covered by the full suite. Initial native-worker 40 suites / 320 checks above are separately scoped, not added to either total.

## Round-2 R1 correction and fixer-observed evidence

**Finding:** runtime-local retained-worker counts respected `RuntimeConfig.max_workers`, but shared Store-global/per-parent admission counted only `agents.state='running'`. Cancellation or Process revocation could free that SQL quota while the original host remained blocked in cleanup. With `max_workers=2` and a Store quota of 1, a second effect could therefore start before the first joined. The earlier 473-workspace / 222-core passing checks did not close this finding.

### Reproduction and bounded implementation

- Before production edits, four new public-runtime regressions **all failed** at `fenced but unjoined Process freed the Store quota`: independent `max_parent_turns=1` and `max_child_turns=1`, each under separate cancel and revoke scenarios. All use `max_workers=2`, blocked host gates, and explicit stop observation. The global cases compete across different roots/parents. Log: `/tmp/process-round2-prefix.log`.
- A connection-local SQLite **TEMP** `effect_worker_holds` table freezes run, agent, root and parent at runtime effect admission. The private retained-start path commits that hold and the existing durable `Started`/running transition in one transaction, before host entry. There is no application migration, schema-10 bump, second durable effect ledger, new public API or queue/replay job. Public trusted `start_parked_effect` remains source-compatible and does not acquire a hold for directly owned work.
- Shared `turn_slot_available` counts the union of live SQL run identities and retained identities: live run plus matching hold counts once; a new run for the same agent counts separately from an unjoined old run. Root, Store-global child and per-parent limits therefore protect provider claims and both Write/Process starts, not only the local Process queue. Unrelated Running records still count; separate Stores have separate holds.
- Runtime Write and Process admission share the retained-start path. Both normal and shutdown/Drop join handling release holds **only after the effect worker joins**, including host error/panic and result-recording errors. Finalization errors cannot skip release; a release failure remains an error and conservatively leaves the hold until Store close. Store/supervisor ownership still spans drain. No transaction crosses an external wait. The typed `ProcessCompletionFailure`, evidence-only result-transaction fallback and object-only parsers from round 1 are unchanged.

### Regression and compatibility checks

The four public regressions now prove second Process admission, trusted Write start and provider claim all remain denied while the fenced first host is blocked. After join, the rejected Process remains Intent with one total host call until a **new explicit dispatch**; provider/Write capacity and the supervisor lease are reusable. Independent-Store admission remains available. Two additional tests cover live-row/hold deduplication and explicit owner closure/reconciliation/Retry creating a new run for the same agent while its old worker is still retained. Expanded shutdown/Drop and real SQL result-transaction/monitor-error tests check shared root quota retention and post-join release.

The existing Write capacity fixture now also exercises Store-global and per-parent quotas below `max_workers`, with direct Store admission checks. The first full workspace attempt failed the older native Write subprocess fixture because it explicitly expected a fenced DB root slot to be free during blocked cleanup (`/tmp/process-round2-workspace.log`). That obsolete assertion was changed, not bypassed: root claims must remain denied; independent child-class Store/executor work still progresses; the root quota becomes reusable only after joined cleanup. This is a necessary test-contract correction, not an unrelated native implementation or provider-stability fix.

### Post-fix validation (round-2 fixer observed, Linux)

| Check | Result |
|---|---|
| Rust 1.96.1 workspace fmt / strict locked all-target Clippy | Pass |
| Rust 1.96.1 locked workspace tests | **479 passed, 10 ignored** |
| Rust 1.96.1 locked workspace build / Unix PTY smoke | Pass |
| Rust 1.89.0 locked `demi-core` tests | **228 passed** |
| Focused native Write composition | **19 passed** across parked-writer, proposal and runtime integration suites |
| 20 default-parallel repetitions each: retained regressions / entire core Process / core Write dispatch / native Process / explicit offline Cargo / native Write blocked cleanup | **120 suite runs / 1,460 executed checks**: 6 + 39 + 11 + 15 + 1 + 1 tests, each × 20 |

The six retained tests are also included in the 39-test whole Process suite; the repetition total counts executed checks, not distinct tests. Native Process has the same 10 ignored helper/supervisor/Cargo entries described above; the Cargo fixture was additionally run explicitly with the same actual-toolchain path and blank fixture HOME/CARGO_HOME, `--offline --locked`. Final validation and all repetitions passed after the obsolete native Write assertion was corrected. Logs: `/tmp/process-round2-{fmt,clippy,workspace-final,build,pty,msrv,native-composition}.log`, `/tmp/process-round2-repeat/{retained,core,write,native,cargo,native-write}-1.log` through `-20.log`. No credentials, live provider, external network, user workspace, macOS execution or unchanged standalone spike execution. Only core admission/runtime, their tests, the necessary native Write fixture and this candidate evidence changed in this fix; no CLI/top-level status/history/dependency/lockfile changes.

## Final review and parent-observed validation (2026-10-18)

The fresh independent Sol xhigh review returned exact **CLEAN in round 3**: three completed rounds / two fix rounds. Round 1 corrected (1) loss of known execution evidence when result persistence or native monitoring failed after complete observation and (2) positional-array acceptance by strict object parsers. Round 2 corrected retained-worker quota release before joined cleanup. Round 3 reviewed the resulting complete library implementation and corrections. The full finding/reproduction/fix record above remains historical evidence; earlier failing checks and pre-fix parent validation are not final acceptance evidence.

Parent-observed Linux validation passed after the fixes:

| Check | Result |
|---|---|
| Rust 1.96.1 workspace fmt / strict locked all-target Clippy | Pass |
| Rust 1.96.1 locked workspace tests | **479 passed, 10 ignored** |
| Rust 1.96.1 locked workspace build / Unix PTY smoke | Pass |
| Rust 1.89.0 locked `demi-core` tests | **228 passed** |

Parent additionally observed **20 default-parallel repetitions each** of the final core Process suite (39 tests), core Write dispatch (11), native Process (15), native Write subprocess (3), and explicitly selected offline Cargo fixture (1): **100 nonempty suite runs / 1,380 executed checks**, all passing. An initial native Write filename filter selected zero tests; it was corrected to the actual `file_edit::subprocess_tests` module and all 20 nonempty repetitions passed. Those empty-filter runs are excluded from the executed-check evidence. The worker separately reports **120 focused suite runs / 1,460 executed checks** after the final fix round (six suites × 20); these repetitions are distinct from the parent runs. No live provider, credentials, external network, user workspace, or macOS execution was used.

## Remaining evidence gaps and next action

The accepted-library coverage limits above remain explicit and are not silently closed by the accepted product scope. In particular, there is no positive shell-fallback sentinel witness, real disk/commit-I/O or pipe/read/wait fault injection, positive file-capability-denial fixture, escaped-process-group/inherited-writer test, or full native capacity matrix. Core quota tests do not establish a complete native matrix. macOS remains fail-closed. The accepted product path has separate CLI/TUI consent/dispatch tests, as listed in [its handoff](process-product.md#tests-and-acceptance-evidence); those tests do not close the native gaps above.

At this accepted library checkpoint, the next action was the Process product boundary. That bounded Linux product path is now accepted; review and validation evidence are recorded in [process-product.md](process-product.md) and [STATUS](../../STATUS.md#process-product-and-offline-mvp-acceptance). DMI-015's offline workflow gate is accepted but is not full MVP acceptance; its former configured-provider manual gate is historical and held under ADR-0005, with redesign implementation/offline fixtures next. Keep no-shell-fallback, no-replay, output privacy, fail-closed macOS, and unsandboxed limitations explicit. No live provider, real credentials, or user workspace without separate authorization.

See [DMI-010](../tickets/done/DMI-010-approved-write-and-process-tools.md), [current project status](../../STATUS.md#process-library-implementation--accepted-2026-10-18), and the retained [legacy accepted contract](process-execution.md), superseded for target native policy by ADR-0005.
