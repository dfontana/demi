**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-001 — Scripted durable kernel

- **Phase / priority:** 0 Foundation / P0
- **Status:** Done — scripted scope validated; see [evidence and limitations](../../../STATUS.md)
- **Depends on:** none
- **Design:** [ADR-0001](../../decisions/0001-kernel-boundary.md), [ADR-0002](../../decisions/0002-durability-and-effects.md), [bootstrap contract](../../BOOTSTRAP-CONTRACT.md)

## Deliver

Implement the contract's frontend-neutral `demi-core` store and scripted runtime: durable roots/children, idempotent commands, ordered events, transcript/mailbox, fenced provider work, recovery and a deterministic delayed scripted provider. Keep SQLite calls off the async executor. No real LLM, unsafe tool, process or Wasm runtime is part of this ticket.

## Acceptance

- Public APIs match or deliberately update `BOOTSTRAP-CONTRACT.md` and the shared model in `crates/demi-core/src/model.rs`.
- Same command ID/content returns the same durable receipt; changed content fails without extra mutation.
- Spawn, send, steer, child completion notification, claim/finish, cancel and retry obey the contract, including cross-root rejection and no notification ping-pong.
- Restart makes persisted transcript, mail and state visible. Stale run/generation completion makes no writes.
- No transaction is held across scripted provider work; bounded workers and shutdown/recovery leave interrupted work in `needs_attention`, not auto-retried.

## How to test

Unit/integration tests against in-memory and temp-file SQLite: command dedupe/mismatch, parent-child flow, process reopen, interrupt/recover, stale completion after cancel, worker panic/error, and concurrent claims. Run `cargo test --workspace`; document any platform-specific locking limitation.
