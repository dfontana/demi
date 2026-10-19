# DMI-016 — Local alternative frontend/API consumer

- **Phase / priority:** 2 Self-host prerequisite / P1
- **Status:** Planned
- **Depends on:** [DMI-014](done/DMI-014-client-command-event-api.md), [DMI-015](DMI-015-mvp-coding-workflow.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [extension requirements](../research/extension-requirements.md)

## Deliver

After the TUI-first MVP gate, expose a second non-Ratatui client using a versioned local protocol (initial candidate: JSON-RPC over stdio, no network listener). Keep protocol transport separate from kernel API and preserve equivalent command, event, dialog and error semantics. This is an alternate local frontend, not a new headless product mode or an authorization boundary. Revisit transport only by ADR if the chosen protocol cannot support a real alternate frontend.

## Acceptance

- A separate client process can list/select agents, read snapshots, submit/cancel/steer commands, use search as a retrieval API (not as a replacement for branch-aware transcript navigation), and replay events without importing TUI crates.
- Schema/version negotiation and malformed/oversized request handling are explicit; process ownership/stdio lifetime do not create duplicate DB recovery owners.
- Client disconnect/reconnect does not cancel durable agents; cursor replay restores state.
- The client cannot bypass host-owned role, task, session-limit, or effect-policy checks. Native file/shell work follows ADR-0005's ordinary OS-user authority and is not gated by per-operation approval; this local protocol does not authenticate callers against other same-user processes or create a sandbox.

## How to test

Spawn a headless client subprocess against a temp DB, run scripted workflow, disconnect mid-turn, reconnect from event cursor and inspect final snapshot. Test malformed JSON, unknown version, request size limits, and simultaneous attempts to own the same DB.
