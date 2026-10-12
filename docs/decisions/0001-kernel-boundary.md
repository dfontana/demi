# ADR-0001: Demi owns the durable agent kernel

- **Status:** Accepted
- **Related:** [Architecture](../ARCHITECTURE.md), [bootstrap contract](../BOOTSTRAP-CONTRACT.md), [DMI-001](../tickets/DMI-001-scripted-durable-kernel.md)

## Context

Demi needs an interactive coding-agent workflow with persistent root/child agents, navigation and control during in-flight work. Frontend frameworks, provider runners and extensions each have their own lifecycle and state assumptions. Letting one own the run loop or DB would make responsive control, crash recovery, and alternate frontends depend on opaque behavior.

## Decision

The target small Rust kernel owns identities, command validation/idempotency, SQLite state, event order, transcripts, mailboxes, scheduling, authorization, effect records and cancellation fencing. Agents are durable records and bounded in-process workers. Provider, tool, component host and frontend code are adapters. No adapter writes the store or decides whether an external effect is authorized. **Implementation status:** the scripted foundation has command IDs, state, mail and fencing but no caller/principal model, capability grants, authorization checks, or external-effect ledger; its same-root source check is only a routing constraint.

The initial public types are in `crates/demi-core/src/model.rs`; the bootstrap surface is provisional and changes require updating its contract. The TUI is a client. All user-visible agent control is addressed by stable ID, not by a nested call stack.

## Consequences

- The kernel has more code/review responsibility, but can make state transitions atomic and host all policy checks.
- Providers and tools return typed proposals/results; kernel checks active run/generation before commit.
- Child completion is durable mail, not synchronous return. Foundation notifications do not wake the parent; MVP await semantics must wake a parent waiting on that child exactly once, while ordinary notifications cannot start an unbounded ping-pong.
- One process and one DB are the initial operational boundary. Multiple processes or remote workers require a separate lease/fencing decision.
- A framework such as Rig may implement provider protocol details but must not replace the Demi supervisor.

## Rejected

- Wrapping an opaque agent runner as scheduler: hides retries/side effects and weakens durable control.
- Child OS processes as the agent model: complicates mailbox durability and control without being needed for concurrency.
- TUI-owned conversation state: prevents other clients and reliable restart.
