# DMI-035 — Useful native file tools

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Done — accepted within the bounded ordinary-authority native file-tool contract
- **Depends on:** [DMI-031](DMI-031-native-tool-trust-policy.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../../decisions/0002-durability-and-effects.md), [Architecture](../../ARCHITECTURE.md), [Security](../../SECURITY.md)

## Bounded acceptance — 2026-10-19

Accepted after a fresh independent Sol xhigh review returned exact **CLEAN** in round 3, following two test-only fix rounds. The prior report-only CHANGES_REQUIRED verdict and pagination-cursor/macOS-source-portability findings are preserved in the historical review record below; generated control-character cursors now round-trip, and the shared test/import block remains fail-closed/portable without enabling macOS shell behavior. The repaired-tree review found no production finding.

Parent validation passed all six checks on Rust 1.96.1 / 1.89.0: fmt, strict workspace Clippy, 655 locked workspace tests (17 ignored), workspace build, Unix PTY smoke, and 274 `demi-core` MSRV tests. Evidence and logs: `/tmp/demi-repair-accepted-validation/`. No macOS compile/run or parity, live provider, credential inspection, external-network test, or real-user-workspace/database validation is claimed. This is bounded DMI-035 acceptance, not DMI-015/MVP completion. See the [repair acceptance and remaining work](../../../STATUS.md#bounded-native-repair-acceptance-2026-10-19).


## Deliver

Replace the legacy writer's direct-child, existing-nonempty, 512-byte-only product limits with ordinary useful native file tools for coding: read/list and create or update nested files, including ordinary paths outside the project directory when the OS user can access them. The working directory is a starting context, not an allowlist. Use OS-user filesystem authority and the DMI-031 role policy; do not require workspace registration or per-operation approval for the target native workflow. Preserve clear errors, ordinary safe save behavior, bounded truthful tool results, and durable effect/outcome recording.

Choose and document stale-edit behavior and how a tool handles changes made by the user between observation and save. Avoid silently clobbering a detected stale target, but do not promise strict filesystem CAS or exactly-once updates. If a result is too large for model context, report explicit truncation and a useful way to inspect more; never claim omitted data was read or returned. The MVP may break old file-tool CLI/API behavior; do not add compatibility shims or migration requirements. Legacy approvals are not authorization for the ordinary-authority replacement.

## Historical implementation/review report — 2026-10-19 (CHANGES_REQUIRED; later resolved)

The findings and CHANGES_REQUIRED verdict below are preserved as issued for that review checkpoint. They are historical, not current: the subsequent bounded acceptance above resolved the findings and passed fresh review/validation.

Ordinary native file-tool implementation is present. Earlier FIFO handling and stale-permissions findings were fixed. The final native-adapter report-only review (round 3 after two fix rounds) returned **CHANGES_REQUIRED**; no further fix round was taken. Remaining findings are:

- **R3 — LOW, `native_files.rs:403–419`:** list/search may return a control-character filename cursor such as `a\nz`, then reject that cursor when requesting the next page. Accept generated cursors or consistently skip and disclose such names.
- **R2 — MED, shared DMI-035/036 source portability:** a portable `native_files` test requires a shell tool even though macOS `ShellHost` deliberately exposes none; Linux-only `MAX_PROPOSAL_BYTES`, `NativeAccess`, and `ToolDefinition` imports also become unused under strict macOS warnings. Gate the assertion/imports; do not enable macOS shell or claim parity. No macOS run occurred.

See [the complete review history, validation, and next action](../../../STATUS.md#current-unresolved-reviews-and-parent-validation-2026-10-19). Keep In progress and unaccepted pending a separate bounded repair, fresh adapter review, and parent validation; do not claim integrated DMI-015 completion.

## Acceptance

- Workers can read/list and create/update nested files under ordinary OS permissions, without the old direct-child/existing-file/512-byte product gate or registration/regrant workflow.
- File tools work outside the initial project directory when permitted by the OS; failed OS permissions remain failures. Neither cwd nor a jj workspace is described as confinement.
- Successful mutations report the observed result accurately; write/save/rename/disk errors are not reported as success. Concurrent or stale changes have an explicit, tested response; no strict CAS/exactly-once claim is made.
- Tool output is bounded for model context, with exact truncation indication and disclosed limits. Sensitive results and paths are not gratuitously copied into diagnostics.
- Mutations preserve run/task provenance, durable intent/outcome and result fencing. No approval prompt is introduced for each ordinary native file operation.
- The replacement does not require old file-path/API compatibility or saved-approval migration. Old approval state never authorizes the new ordinary native tool policy; no old-schema conversion gate is required.

## How to test

Use temporary directories and deterministic fixtures for nested create/read/update, OS permission errors, outside-root paths, Unicode/binary/large files, stale edits, user-created files, atomic-save failures, disk-full/write failures where injectable, output truncation, cancellation/restart, and late-result fencing. Do not touch the actual workspace or database.

## Non-goals

No sandbox/path confinement, authenticated ACL, strict compare-and-swap, remote filesystem, Wasm guest access, or exact-once mutation guarantee. Command execution is DMI-036.
