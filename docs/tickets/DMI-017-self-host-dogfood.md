# DMI-017 — Self-host dogfood workflow

- **Phase / priority:** 2 Self-host exit gate / P0
- **Status:** Planned
- **Depends on:** [DMI-015](DMI-015-mvp-coding-workflow.md), [DMI-016](DMI-016-alternative-frontend.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Use Demi to inspect, edit, build and test the Demi repository through the same audited tools intended for users. Keep a human operator in control. Use children for bounded independent review/work only after the scheduler and ACL tests pass.

## Acceptance

- A reproducible dogfood task can inspect source, propose/apply an approved patch, run approved build/tests and report evidence.
- Human can navigate to every agent, inspect mail/transcript, steer and cancel any child; root remains responsive under parallel children.
- Restart/recovery preserves outstanding work and exposes ambiguous provider/tool calls without silent duplicate effects.
- A native safe mode can inspect and recover project/DB state if provider, plugin or UI extension fails.

## How to test

Run at least one bounded end-to-end task on a disposable checkout and retain sanitized command/test evidence. Inject a restart during a child task and verify resume/attention flow. Record operational gaps as tickets; do not claim autonomous or unattended safety.
