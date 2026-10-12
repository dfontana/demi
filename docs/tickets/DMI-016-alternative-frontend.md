# DMI-016 — Local alternative frontend/API consumer

- **Phase / priority:** 2 Self-host prerequisite / P1
- **Status:** Planned
- **Depends on:** [DMI-014](DMI-014-client-command-event-api.md), [DMI-015](DMI-015-mvp-coding-workflow.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Expose a second non-Ratatui client using a versioned local protocol (initial candidate: JSON-RPC over stdio, no network listener). Keep protocol transport separate from kernel API and preserve equivalent command, event, dialog and error semantics. Revisit transport only by ADR if the chosen protocol cannot support a real alternate frontend.

## Acceptance

- A separate client process can list/select agents, read snapshots, submit/cancel/steer commands, search, and replay events without importing TUI crates.
- Schema/version negotiation and malformed/oversized request handling are explicit; process ownership/stdio lifetime do not create duplicate DB recovery owners.
- Client disconnect/reconnect does not cancel durable agents; cursor replay restores state.
- This endpoint cannot bypass the same authentication/authorization/approval checks as TUI.

## How to test

Spawn a headless client subprocess against a temp DB, run scripted workflow, disconnect mid-turn, reconnect from event cursor and inspect final snapshot. Test malformed JSON, unknown version, request size limits, and simultaneous attempts to own the same DB.
