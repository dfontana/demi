# DMI-014 — Frontend-neutral commands and replayable events

- **Phase / priority:** 1 MVP / P0
- **Status:** Planned
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md)
- **Design:** [ADR-0001](../decisions/0001-kernel-boundary.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Stabilize a client API for command submission, agent list/snapshot/search and event replay/follow. Include the host-authorized caller context and the typed model-directed agent-control operations delivered by DMI-011 (`spawn_agent`, `await_agent`, `message_agent`, `request_input`). The same contract serves Ratatui and later frontend transports. Receipts mean durably accepted; final outcomes and best-effort stream progress are typed separately.

## Acceptance

- Commands include stable idempotency identity and a caller/principal context authenticated or derived by the host, not accepted as unchecked model-supplied identity; duplicate behavior is deterministic.
- Events have monotonic cursor, schema version, agent/run identity and origin; replay after cursor has no gaps/duplicates under concurrent writes and subscription start.
- Snapshot-plus-subscribe cannot miss the transition between fetching snapshot and following events.
- Slow/disconnected consumers are bounded and can resume from cursor; no UI or DB writer is blocked by a subscriber.
- API types contain no Ratatui, provider-SDK, rusqlite or Wasmtime runtime types.

## How to test

Contract test both scripted TUI adapter and in-process fake client; race event writes with replay/subscribe and reconnect after dropped updates. Assert a durable final message can always be recovered from snapshot/events after missed transient deltas. Test caller scope enforcement and typed model-agent operations, including an awaited child completion wake event without duplicate replay.
