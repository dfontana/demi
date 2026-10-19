**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-002 — Responsive scripted Ratatui control surface

- **Phase / priority:** 0 Foundation / P0
- **Status:** Done — unit/render tests and real PTY control/restart/restoration smoke; see [evidence](../../../STATUS.md)
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md)
- **Design:** [Architecture](../../ARCHITECTURE.md), [bootstrap contract](../../BOOTSTRAP-CONTRACT.md)

## Deliver

A Ratatui client over the public core API. Display agent list/status and selected transcript; allow create/root selection, spawn, view any agent, send/steer, cancel/retry, and user response to `waiting_input`. Keep terminal restoration safe on errors/signals. The scripted provider is only a deterministic development fixture.

## Acceptance

- A delayed child turn does not block rendering, input, navigation, or control of a different agent.
- Status, pending mail and errors are legible; selecting another agent does not change agent ownership or cancel a turn.
- Cancel/steer/retry target the selected stable ID and show durable acceptance/result distinctly.
- TUI uses no direct DB access; runtime is shut down cleanly and terminal is restored on normal exit and error.

## How to test

Add UI/state tests for navigation and command targets. Run scripted demo manually: spawn child, start a delayed turn, navigate to root, send/steer, cancel child, reopen app and inspect state. Exercise terminal restoration on early failure where feasible.
