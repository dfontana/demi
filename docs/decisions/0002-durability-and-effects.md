# ADR-0002: Durable state is transactional; external effects are not exactly-once

- **Status:** Accepted
- **Related:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md), [DMI-007](../tickets/DMI-007-effect-ledger-crash-matrix.md)

## Context

SQLite can atomically commit Demi-owned state, but cannot atomically commit a filesystem write, provider request, subprocess, Wasm host call or remote MCP action. A crash between external effect and result persistence creates ambiguity. Dropping an async task on cancel is not rollback.

## Decision

This is the target protocol for real external effects. DMI-007 implements a trusted-native invocation ledger for scripted provider turns and host-declared future effects. There is still no real provider/tool host or authenticated caller: this ledger does not make a model or plugin trusted, and `needs_attention` alone is not proof of an external effect.

SQLite is the initial single-process durable store. Each accepted command transactionally records idempotency and relevant state/event/mail/transcript changes. The event stream is an audit/replay cursor with materialized projections; it is not yet promised to reconstruct every table. Keep write transactions short and never cross an external call or approval wait.

Before an external call, persist invocation identity and intent, then commit a single-dispatch start winner; afterward persist observed result. Record effect class and outcome. Intent-only calls become `not_started` (or `cancelled` before dispatch); interrupted starts become `unknown`/`needs_attention`; completed outcomes stay known. No class replays automatically. Read-only and recipient-key-idempotent calls allow an explicit retry path (the latter retains its recipient key); unknown unsafe/reconcilable work blocks retry until trusted operator reconciliation with evidence. Provider retry is explicit because billing/completion may have occurred. Intermediate effect success can be committed without ending the run; final results are fenced by run ID and generation and committed with transcript/FTS. A trusted host supplies a non-secret canonical-operation fingerprint; matching it and the recipient key/metadata blocks accidental changed-content retries but does not authenticate the host or independently verify effect content. Cancellation rejects stale run results, may retain late-effect audit evidence, but cannot undo completed effects.

## Consequences

- No “exactly once” claim for tools or providers. Idempotency keys prevent duplicates only when the recipient honors them.
- Unsafe tools need approval and visible ambiguous-outcome resolution before release.
- Searchable FTS/context projections must update atomically or be rebuildable; compaction preserves source references.
- Recovery, backup/restore, WAL/migration and before/during/after-effect fault injection are acceptance tests, not optional polish.
- Additional processes/workers require leases plus fencing generations before rollout.
