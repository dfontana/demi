# DMI-036 — Ordinary Unix shell and ephemeral output artifacts

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Done — accepted within the bounded ordinary Unix shell/output-artifact contract
- **Depends on:** [DMI-031](DMI-031-native-tool-trust-policy.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../../decisions/0002-durability-and-effects.md), [Architecture](../../ARCHITECTURE.md), [Security](../../SECURITY.md)

## Bounded acceptance — 2026-10-19

Accepted after a fresh independent Sol xhigh review returned exact **CLEAN** in round 3, following two test-only fix rounds. The prior report-only CHANGES_REQUIRED verdict and capture-path-substitution/macOS-source-portability findings are preserved in the historical review record below; output capture now retains and verifies the original artifact identity, and shared platform-specific tests/imports remain fail-closed without claiming macOS parity. The repaired-tree review found no production finding.

Parent validation passed all six checks on Rust 1.96.1 / 1.89.0: fmt, strict workspace Clippy, 655 locked workspace tests (17 ignored), workspace build, Unix PTY smoke, and 274 `demi-core` MSRV tests. Evidence and logs: `/tmp/demi-repair-accepted-validation/`. No macOS compile/run or parity, live provider, credential inspection, external-network test, or real-user-workspace/database validation is claimed. This is bounded DMI-036 acceptance, not DMI-015/MVP completion. See the [repair acceptance and remaining work](../../../STATUS.md#bounded-native-repair-acceptance-2026-10-19).


## Deliver

Provide a worker execution tool for ordinary Unix shell command text (including pipelines and scripts) in its assigned working directory. The MVP may replace/break the legacy Process CLI/API/config behavior; do not build compatibility or migration paths. Never reinterpret a legacy Process approval as authorization for shell execution. Accept an agent-supplied optional timeout in seconds. **If timeout is omitted, there is no deadline**; do not add an undocumented default. Show running/elapsed status and request cancellation or termination explicitly. A timeout/cancel cannot promise rollback, kill every escaped descendant, or eliminate orphan work after crashes.

Run with the fully inherited environment of the launching process, including variables that may hold provider credentials; do not apply the legacy fixed allowlist or claim secret stripping. Avoid gratuitously printing environment values or leaking unrelated database/provider file descriptors. Commands and children have ambient authority permitted to the OS user, including network and files outside cwd. This is not a sandbox.

Capture full stdout and stderr to private temporary output files with **no harness log-size cap**. External disk quotas are the user's responsibility. Surface output-file creation/write/disk-full failures honestly. Return a bounded deterministic first-N/last-N excerpt, explicit omission marker, and full-output file location so the agent can inspect/search the artifact. The marker is not an LLM summary. Select and document concrete byte/line bounds, UTF-8 behavior, stdout/stderr layout, live output behavior, and short-output deduplication. Full logs are ephemeral and may disappear after restart/cleanup; persist the bounded result and observed exit/timeout/cancel outcome through the normal durable protocol. A missing artifact is not evidence that a completed operation is uncertain; a surviving artifact is not proof that a final outcome was durably recorded.

## Historical implementation/review report — 2026-10-19 (CHANGES_REQUIRED; later resolved)

The findings and CHANGES_REQUIRED verdict below are preserved as issued for that review checkpoint. They are historical, not current: the subsequent bounded acceptance above resolved the findings and passed fresh review/validation.

Ordinary native shell implementation is present. Earlier FD-limit, FIFO-artifact, and undersized-proposal findings were fixed: Linux `close_range` is required and fails closed if unavailable; artifact reads use nonblocking regular-file checks; command/argument/proposal bounds are 3,072/4,096/8,192 bytes. The final native-adapter report-only review (round 3 after two fix rounds) returned **CHANGES_REQUIRED**, with no further fix round. Remaining findings are:

- **R1 — MED, `shell.rs:727`:** replacing `stdout.log` with a different regular file caused capture to report `capture_complete=true`, `bytes_seen=16`, excerpt `REPLACEMENT_NOT_STDOUT`, and no capture error despite observed exit 37. Pin/retain capture-file identity or reject substitution; report capture failure while preserving the observed exit.
- **R2 — MED, shared DMI-035/036 source portability:** macOS `ShellHost` deliberately exposes no shell tools, yet a portable `native_files` test requires one; Linux-only `MAX_PROPOSAL_BYTES`, `NativeAccess`, and `ToolDefinition` imports become unused under strict macOS warnings. Gate the test assertion/imports. This is a source portability defect, not a request to enable shell or a parity claim; no macOS run occurred.

The separate DMI-035 cursor-pagination finding is also part of this review's three unresolved findings. See [the complete review history, validation, and next action](../../../STATUS.md#current-unresolved-reviews-and-parent-validation-2026-10-19). Keep In progress and unaccepted pending a separate bounded repair, fresh adapter review, and parent validation; do not claim macOS parity or integrated DMI-015 completion.

## Acceptance

- Pipelines/scripts execute as ordinary Unix shell commands in the explicit assigned cwd, with full inherited environment and no secret-filtering claim. Unrelated open DB/provider descriptors are not exposed to the child.
- Omitted timeout means no deadline; an explicit timeout is measured in seconds. Running/elapsed state and cancellation are visible; results distinguish exit, timeout, cancellation, and failure to capture output.
- Full output has no harness byte cap and is written privately outside the durable database. A capture failure cannot masquerade as complete output or success.
- The model-facing result uses documented bounded head/tail rules with stable omission marker, useful artifact location, deterministic stream layout, and defined UTF-8/short-output behavior.
- Bounded result and actual observed exit/timeout/cancel outcome are persisted. Artifact cleanup/restart disappearance is handled gracefully and does not rewrite the operation outcome.
- Ambiguous starts are not automatically replayed; explicit retry is a separate linked attempt. Process-group termination limitations, ambient authority, and unbounded disk-growth risk are documented.
- Implementation targets Linux/macOS only; unsupported platform behavior fails closed and is not represented as parity.

## How to test

Use a fixture shell and disposable directories. Verify pipelines, script execution, assigned cwd, synthetic inherited-environment sentinel, unrelated descriptor closure, omitted vs explicit timeout, elapsed state/cancellation, stdout/stderr ordering and bounds, output larger than the model excerpt, omission marker, ephemeral-artifact deletion/restart, disk-write failure injection, durable observed outcome, and no auto-replay of ambiguous starts. No real credentials, network, or user workspace are used.

## Non-goals

No command allowlist, fixed environment filter, timeout when omitted, harness output-file size cap, durable full-output archive/database copy, monetary limit, sandbox, rollback guarantee, or agent subprocess model. MCP stdio servers are a distinct future subprocess use case.
