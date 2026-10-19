# ADR-0004: Reuse small libraries; Rig adoption requires a bounded low-level spike

- **Status:** Accepted; DMI-005 gate completed and superseded operationally by the production DMI-006 adapter
- **Related:** [Architecture](../ARCHITECTURE.md), [DMI-005](../tickets/done/DMI-005-rig-low-level-spike.md), [DMI-006](../tickets/done/DMI-006-verified-streaming-provider.md)

## Current scope and retained evidence

[ADR-0005](0005-low-friction-tui-and-native-execution.md) keeps the provider-neutral small kernel and narrow reuse policy. The standalone Rig source/CI lane is retired after production supersession; retained [Rig research](../research/rig-spike.md) is historical evidence, not a still-runnable source requirement. The original gate and candidate wording below record the decision sequence. Production adapter fixtures, not rerunning the retired spike, validate the current integration. Its OpenAI support does not imply support for every Pi provider/model; the target eligible pool must contain only genuinely supported/usable identities, with ordinary default/cheap selection, explicit user choices and advisor escalation as ADR-0005 specifies.

## Context

A coding agent benefits from ecosystem libraries, but an agent framework can own retries, tool execution and turn lifecycle that Demi must persist and supervise. Rig appears useful for provider abstractions; the needed contract is low-level streaming and normalized tool calls, not its orchestration loop. Wasmtime and SQLite similarly require version-specific validation before implementation choices are fixed.

## Decision

Reuse focused libraries for transport, serialization, SQLite, terminal IO and Wasmtime where they fit, but keep stable Demi domain contracts free of their types. Do **not** adopt Rig as the scheduler or agent runner. DMI-005 accepts the tested low-level Rig API as a candidate for a Demi-owned provider adapter, without adding a production dependency yet.

Rust dependency policy: prefer the standard library or a narrow, maintained crate over a framework when that keeps policy and lifecycle visible. Before adding a direct dependency, record why it is needed, its license/MSRV/platform support, maintenance/security posture, and relevant transitive footprint; pin and review version changes. Do not add a crate solely to wrap an existing direct dependency or leak third-party types into public kernel contracts. Wasmtime and other high-impact dependencies require a tested version decision; build-time guest toolchains are not implicit runtime requirements. Run a bounded spike against one candidate provider API using controlled responses. Adopt Rig only if a pinned supported version exposes low-level typed streaming, tool-call/result conversion, usage, structured errors and cancellation/deadlines without hidden retries or taking transcript ownership. Record version/API and comparison evidence in the ticket. If it fails any required capability, write the narrow native provider adapter.

No spike blocks the scripted foundation. The native provider adapter is behind Demi's own interface either way. Re-evaluate other framework reuse only with an explicit ADR.

## DMI-005 outcome — low-level Rig passes; isolate the adapter

The standalone spike pinned `rig-core` 0.44.0 and exercised its low-level OpenAI Chat Completions stream against a loopback SSE server. It reconstructed partial text and tool arguments, preserved provider call IDs and usage, converted a tool result under the same ID, surfaced structured HTTP/SSE errors (including errors retained at `finish()`), observed cancellation/deadline by dropping the stream and a verified client disconnect, and confirmed no hidden retry or tool loop in the tested path. A test-only in-memory journal demonstrated intent-before-network and caller-owned commit ordering; it is not the production effect ledger. Retained historical evidence: [Rig spike research](../research/rig-spike.md).

**Adopt the low-level Rig API as the DMI-006 candidate**, not Rig's agent runner. All exercised functional gates pass. Rejecting it solely to preserve the *current* core's Rust 1.89 MSRV would trade a maintained stream/wire-normalization library for a custom parser; the future Wasmtime integration already needs Rust >=1.96. Rig 0.44.0 (`rig-core`, `rig-http`, `rig-reqwest`) requires Rust >=1.95, so a **future standalone provider adapter must declare a minimum Rust 1.96** if combined with the planned Wasmtime-capable application. The kernel remains 1.89 today; do not silently bump its MSRV or add Rig to the current workspace in this spike. DMI-006 must explicitly decide the application/adapter build layout and toolchain, audit the 178-package standalone graph and transport, pin and test the actual integration, and preserve Demi-owned intents, retries, tool policy, cancellation and results. If integration cannot satisfy these boundaries, use a narrow direct adapter and record that concrete failure. This is a go for bounded reuse, not a production dependency approval or a claim of cross-provider coverage.

## DMI-006 application boundary (production dependency, opt-in)

The production `demi-provider` crate pins `rig-core`, `rig-http` and `rig-reqwest` exactly to 0.44.0 and adopts only `Model::stream`, typed events, Rig's SSE framer and `finish()` for OpenAI Chat Completions. A narrow reqwest transport bounds the raw stream before Rig decoding and declines to buffer error bodies. Demi owns projection, 90s deadline, dispatch/final persistence, retry, tool policy and sanitized error mapping. Production endpoint is fixed HTTPS, redirects/proxies disabled. The CLI defaults to ScriptedProvider; explicit `tui --provider openai --model MODEL` requires `OPENAI_API_KEY`. Root application/provider MSRV is now 1.96 (validated 1.96.1); `demi-core` declares and tests 1.89 independently. This intentionally revises the spike's earlier *no-production-dependency-yet* state, without silently raising the core MSRV. [Implementation, dependency footprint and unresolved security gaps](../research/provider-adapter.md).

## Decision gate / acceptance

The completed `DMI-005` gate required: partial text/tool-call stream reconstruction; stable call IDs and tool results; cancellation; request/usage/error metadata; a deliberate no-retry policy; and a test proving Demi can persist intent before invocation and commit the final result itself. If the experiment is inconclusive, default to the narrow adapter and document the unresolved point rather than adding an opaque runner. `DMI-030` records dependency-policy compliance and a version/license/security inventory at release.
