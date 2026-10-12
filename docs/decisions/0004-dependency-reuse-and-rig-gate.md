# ADR-0004: Reuse small libraries; Rig adoption requires a bounded low-level spike

- **Status:** Accepted gate; provider dependency undecided
- **Related:** [Architecture](../ARCHITECTURE.md), [DMI-005](../tickets/DMI-005-rig-low-level-spike.md), [DMI-006](../tickets/DMI-006-verified-streaming-provider.md)

## Context

A coding agent benefits from ecosystem libraries, but an agent framework can own retries, tool execution and turn lifecycle that Demi must persist and supervise. Rig appears useful for provider abstractions; the needed contract is low-level streaming and normalized tool calls, not its orchestration loop. Wasmtime and SQLite similarly require version-specific validation before implementation choices are fixed.

## Decision

Reuse focused libraries for transport, serialization, SQLite, terminal IO and Wasmtime where they fit, but keep stable Demi domain contracts free of their types. Do **not** adopt Rig as the scheduler, agent runner, or unconditional dependency yet.

Rust dependency policy: prefer the standard library or a narrow, maintained crate over a framework when that keeps policy and lifecycle visible. Before adding a direct dependency, record why it is needed, its license/MSRV/platform support, maintenance/security posture, and relevant transitive footprint; pin and review version changes. Do not add a crate solely to wrap an existing direct dependency or leak third-party types into public kernel contracts. Wasmtime and other high-impact dependencies require a tested version decision; build-time guest toolchains are not implicit runtime requirements. Run a bounded spike against one candidate real provider. Adopt Rig only if a pinned supported version exposes low-level typed streaming, tool-call/result conversion, usage, structured errors and cancellation/deadlines without hidden retries or taking transcript ownership. Record version/API and comparison evidence in the ticket. If it fails any required capability, write the narrow native provider adapter.

No spike blocks the scripted foundation. The native provider adapter is behind Demi's own interface either way. Re-evaluate other framework reuse only with an explicit ADR.

## Decision gate / acceptance

`DMI-005` must demonstrate: partial text/tool-call stream reconstruction; stable call IDs and tool results; cancellation; request/usage/error metadata; a deliberate no-retry policy; and a test proving Demi can persist intent before invocation and commit the final result itself. If the experiment is inconclusive, default to the narrow adapter and document the unresolved point rather than adding an opaque runner. `DMI-030` records dependency-policy compliance and a version/license/security inventory at release.
