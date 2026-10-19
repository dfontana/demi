# DMI-036 — Ordinary Unix shell and ephemeral output artifacts

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** In progress
- **Depends on:** [DMI-031](DMI-031-native-tool-trust-policy.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Provide a worker execution tool for ordinary Unix shell command text (including pipelines and scripts) in its assigned working directory. The MVP may replace/break the legacy Process CLI/API/config behavior; do not build compatibility or migration paths. Never reinterpret a legacy Process approval as authorization for shell execution. Accept an agent-supplied optional timeout in seconds. **If timeout is omitted, there is no deadline**; do not add an undocumented default. Show running/elapsed status and request cancellation or termination explicitly. A timeout/cancel cannot promise rollback, kill every escaped descendant, or eliminate orphan work after crashes.

Run with the fully inherited environment of the launching process, including variables that may hold provider credentials; do not apply the legacy fixed allowlist or claim secret stripping. Avoid gratuitously printing environment values or leaking unrelated database/provider file descriptors. Commands and children have ambient authority permitted to the OS user, including network and files outside cwd. This is not a sandbox.

Capture full stdout and stderr to private temporary output files with **no harness log-size cap**. External disk quotas are the user's responsibility. Surface output-file creation/write/disk-full failures honestly. Return a bounded deterministic first-N/last-N excerpt, explicit omission marker, and full-output file location so the agent can inspect/search the artifact. The marker is not an LLM summary. Select and document concrete byte/line bounds, UTF-8 behavior, stdout/stderr layout, live output behavior, and short-output deduplication. Full logs are ephemeral and may disappear after restart/cleanup; persist the bounded result and observed exit/timeout/cancel outcome through the normal durable protocol. A missing artifact is not evidence that a completed operation is uncertain; a surviving artifact is not proof that a final outcome was durably recorded.

## Implementation progress — 2026-10-19

Ordinary native shell implementation is present in the current revision. Parent review and acceptance are pending; related native-adapter review items remain unresolved: R1 FIFO handling, R2 permissions, and R3 file-descriptor fallback. Keep this ticket In progress until parent review and required validation pass. No macOS parity or integrated DMI-015 completion is claimed.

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
