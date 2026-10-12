# DMI-010 — Approval-gated file edits and process execution

- **Phase / priority:** 1 MVP safety gate / P0
- **Status:** Planned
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

## How to test

Mock approval and process runner in CI. Test changed-argument approval rejection, shell-injection strings passed as data, time/output limits, cancellation, process error, exact diff, path race and effect-ledger crash points. Any real OS-process test must use a disposable temp directory and harmless executable.
