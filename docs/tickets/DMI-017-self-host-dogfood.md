# DMI-017 — Self-host dogfood workflow

- **Phase / priority:** 2 Self-host exit gate / P0
- **Status:** Planned
- **Depends on:** [DMI-015](DMI-015-mvp-coding-workflow.md), [DMI-016](DMI-016-alternative-frontend.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

After the redesigned MVP gate, use Demi through the TUI-first workflow to inspect, edit, build and test a disposable Demi checkout with the same native tools intended for users. Keep a human operator able to inspect, steer, or stop work. Native tools have ordinary OS-user authority, not per-operation approvals or a sandbox; use only a disposable checkout. Use children for bounded independent work after scheduler, role, and result-fencing tests pass.

## Acceptance

- A reproducible dogfood task can inspect source, edit/apply a patch under ordinary native authority, run tests, and report observed evidence without implying a separate per-operation approval gate.
- Human can navigate to every agent, inspect mail/transcript, steer and cancel any child; root remains responsive under parallel children.
- Reopen restores outstanding work paused; explicit continuation and interruption choices preserve ambiguous outcomes without automatic replay.
- A native in-app TUI safe path can inspect/recover project and DB state if provider, plugin, or UI extension fails; this is not a new headless database-administration CLI.

## How to test

Run at least one bounded end-to-end task on a disposable checkout and retain sanitized command/test evidence. Inject a restart during a child task and verify paused restoration and explicit continuation/recovery. Record operational gaps as tickets; do not claim autonomous or unattended safety, confinement, or rollback.
