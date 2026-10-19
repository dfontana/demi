# ADR-0002: Durable state is transactional; external effects are not exactly-once

- **Status:** Accepted durability invariants; native approval/operator-reconciliation and startup policy partially superseded by [ADR-0005](0005-low-friction-tui-and-native-execution.md)
- **Related:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md), [DMI-007](../tickets/done/DMI-007-effect-ledger-crash-matrix.md)

## Context

SQLite can atomically commit Demi-owned state, but cannot atomically commit a filesystem write, provider request, subprocess, Wasm host call or remote MCP action. A crash between external effect and result persistence creates ambiguity. Dropping an async task on cancel is not rollback.

## Decision

This remains the durability protocol for external effects, subject to ADR-0005's native policy below. DMI-007 originally implemented the trusted-native ledger for scripted turns; current opt-in provider/native hosts use it too. Native Store APIs remain trusted rather than authenticated RPC. The ledger does not make a model/plugin trusted, and `needs_attention` alone is not proof of an external effect.

SQLite is the initial single-process durable store. Each accepted command transactionally records idempotency and relevant state/event/mail/transcript changes. The event stream is an audit/replay cursor with materialized projections; it is not yet promised to reconstruct every table. Keep write transactions short and never cross an external call or approval wait.

Before an external call, persist invocation identity and intent, then commit a single-dispatch start winner; afterward persist observed result. Record effect class and outcome. Intent-only calls become `not_started` (or `cancelled` before dispatch); interrupted starts become `unknown`/`needs_attention`; completed outcomes stay known. No class replays automatically. Read-only and recipient-key-idempotent calls allow an explicit retry path (the latter retains its recipient key); in the shipped legacy contract, unknown unsafe/reconcilable work blocks retry until trusted operator reconciliation with evidence. Provider retry is explicit because billing/completion may have occurred. Intermediate effect success can be committed without ending the run; final results are fenced by run ID and generation and committed with transcript/FTS. A trusted host supplies a non-secret canonical-operation fingerprint; matching it and the recipient key/metadata blocks accidental changed-content retries but does not authenticate the host or independently verify effect content. Cancellation rejects stale run results, may retain late-effect audit evidence, but cannot undo completed effects.

## Native policy supersession (ADR-0005)

Reopen conversation/task state **paused**, without automatic provider/tool scheduling. Native per-operation approvals, mandatory operator-evidence reconciliation and manual call-pair closure are no longer target prerequisites. Offer explicit user **Retry** as a **new linked attempt**, **Stop**, or **Let the agent decide** to investigate/repair under ordinary task authority. Warn that old effects/billing may already have occurred and an old process may remain. Harness-owned bookkeeping/pair repair must preserve the old uncertainty, known observations, provenance, ordering and late-result fences; never reset the old row, fabricate a result or infer not-started. No ambiguous operation is blindly replayed on startup/navigation or by model-independent retry loops. The current legacy APIs still require their documented closure/reconciliation steps until migrated. Future guest capability checks remain unchanged.

## Consequences

- No “exactly once” claim for tools or providers. Idempotency keys prevent duplicates only when the recipient honors them.
- Shipped legacy unsafe tools require exact approval/operator resolution; ADR-0005 replaces those native policy steps while retaining visible uncertainty, explicit linked user retry and no blind replay. Guest/import permissions remain a separate boundary.
- Searchable FTS/context projections must update atomically or be rebuildable; compaction preserves source references.
- Recovery, backup/restore, WAL/migration and before/during/after-effect fault injection are acceptance tests, not optional polish.
- Additional processes/workers require leases plus fencing generations before rollout.
