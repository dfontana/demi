# ADR-0003: Wasmtime Components are the extension boundary; host grants are authority

- **Status:** Accepted direction; implementation gated on spike
- **Related:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md), [DMI-004](../tickets/DMI-004-wasmtime-readonly-spike.md), [DMI-019](../tickets/DMI-019-versioned-wit-tool-host.md)

## Context

Demi requires replaceable tools, providers, UI/input/rendering and skill sources without exposing Rust internals, terminal objects, ambient filesystem or credentials. A component ABI gives typed versioned interfaces; Wasm alone does not define the host's security policy or make host calls reversible.

## Decision

Use Wasmtime Component Model and versioned WIT as the target plugin boundary. Capabilities are explicit and scoped; the host validates every import/invocation and owns grants, schemas, scheduling, persistence and effect classification. No unrestricted WASI filesystem, network, process, environment or secrets by default. Bound guest resources and call duration. Pin component identity/version for in-flight work and check revocation at each host call.

Prove the chosen Wasmtime async/cancellation/limit APIs with an early **read-only** component and fixtures before enabling real unsafe tools. Implement worlds incrementally: tools first, then provider, semantic UI/dialogs, input, a full semantic application-view world, tool-result renderers and skill/resources. The view world must be able to replace the whole application presentation/action flow from host-provided state; tool rows, themes and prompt templates alone are not full frontend replacement. Native behavior/plain-text rendering remains a fallback. Portable authoring examples demonstrate at least two guest languages without promising automatic support for any language/toolchain. WIT version, component digest and requested grants are distinct values; an update or expanded grant requires review.

## Consequences

- ABI details remain open until the spike tests current Wasmtime APIs; do not pretend Rust async cancellation kills host effects.
- A manifest request is not a grant, and component author annotations cannot elevate permissions.
- Host-mediated path and network capabilities need their own tests. Denying ambient WASI does not by itself validate host logic.
- UI guests return semantic models/actions; host owns terminal paint, focus, fallback and hot-path timing.
- Full UI/provider/resource parity is later than the one-tool proof and MVP.
