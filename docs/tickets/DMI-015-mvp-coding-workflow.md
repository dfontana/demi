# DMI-015 — Usable MVP coding workflow gate

- **Phase / priority:** 1 MVP exit gate / P0
- **Status:** Planned
- **Depends on:** [DMI-006](DMI-006-verified-streaming-provider.md), [DMI-007](DMI-007-effect-ledger-crash-matrix.md), [DMI-008](DMI-008-safe-read-tools.md), [DMI-009](DMI-009-workspace-path-confinement.md), [DMI-010](DMI-010-approved-write-and-process-tools.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md), [DMI-012](DMI-012-context-search-compaction.md), [DMI-013](DMI-013-on-demand-skills.md), [DMI-014](DMI-014-client-command-event-api.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

One documented, reproducible vertical workflow: ask the real provider to inspect a repository, delegate a bounded subtask before local implementation, await and receive the child result, propose a bounded edit, request user approval, apply it, run an approved test, and report the result. The model must also be able to message an authorized child and request user input. A child can be spawned and controlled without freezing the root UI. User-requested sibling fan-out is bounded; no unconstrained recursive delegation. This is an MVP gate, not a security certification.

## Acceptance

- Works on a disposable fixture workspace and one configured provider without API keys in test artifacts.
- Read/edit/process tools all use common ACL, path, approval and effect ledger; no approval bypass through nested tool/provider output.
- Steer/cancel and child navigation work during a delayed stream/tool; late results are fenced. `await_agent` parks the parent; awaited child completion durably delivers the result and wakes the parent exactly once. Duplicate notifications do not create duplicate turns or echo loops.
- Crash matrix leaves ambiguous effects visible as `needs_attention`; restart recovers transcripts, mail, search and pending operator actions.
- User can inspect exact proposed mutation/process command before approving and can decline without effect. A deterministic model fixture verifies delegation-first root behavior, `spawn_agent`/`await_agent`/`message_agent`/`request_input`, and explicit user fan-out at and above configured bounds.

## How to test

Automated end-to-end test uses mock provider/tool/process/approval with scripted failpoints and delayed children; cover parent wakeup/restart, request-input/resume, quota rejection, and no notification echo. Manual smoke with a real opt-in provider and disposable repo documents setup and sanitized outcomes. Do not record benchmarks or mark MVP done without observed test results.
