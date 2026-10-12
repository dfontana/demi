# ADR-0002: Durable state is transactional; external effects are not exactly-once

- **Status:** Accepted
- **Related:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md), [DMI-007](../tickets/DMI-007-effect-ledger-crash-matrix.md)

## Context

SQLite can atomically commit Demi-owned state, but cannot atomically commit a filesystem write, provider request, subprocess, Wasm host call or remote MCP action. A crash between external effect and result persistence creates ambiguity. Dropping an async task on cancel is not rollback.

## Decision

This is the target protocol for real external effects. The current scripted foundation has no real provider/tool effects or invocation ledger; its `needs_attention` state is run recovery, not evidence about a particular external effect.

SQLite is the initial single-process durable store. Each accepted command transactionally records idempotency and relevant state/event/mail/transcript changes. The event stream is an audit/replay cursor with materialized projections; it is not yet promised to reconstruct every table. Keep write transactions short and never cross an external call or approval wait.

Before an external call, persist invocation identity and intent; afterward persist observed result. Record effect class and outcome. A crash in an ambiguous interval becomes `unknown`/`needs_attention` except when the operation's idempotency or reconciliation contract proves retry safe. Provider retry is explicit because billing/completion may have occurred. Final results are fenced by run ID and generation. Cancellation rejects stale results but cannot undo completed effects.

## Consequences

- No “exactly once” claim for tools or providers. Idempotency keys prevent duplicates only when the recipient honors them.
- Unsafe tools need approval and visible ambiguous-outcome resolution before release.
- Searchable FTS/context projections must update atomically or be rebuildable; compaction preserves source references.
- Recovery, backup/restore, WAL/migration and before/during/after-effect fault injection are acceptance tests, not optional polish.
- Additional processes/workers require leases plus fencing generations before rollout.
