# ADR-0003: Wasmtime Components are the extension boundary; host grants are authority

- **Status:** Accepted direction; read-only feasibility spike passed, production integration remains gated
- **Related:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md), [DMI-004](../tickets/done/DMI-004-wasmtime-readonly-spike.md), [DMI-019](../tickets/DMI-019-versioned-wit-tool-host.md)

## Relationship to ADR-0005

[ADR-0005](0005-low-friction-tui-and-native-execution.md) changes ordinary **native** workflow/authority, not this future guest boundary. Native workers' inherited task access, full shell environment and advisor tools do not imply ambient guest imports, RPC authority, executable extension/package enablement or MCP access. Automatic text-only project skills/prompts require no trust prompt; executable components remain capability-scoped. The original native-tool prerequisite sequence below is historical; guest no-ambient authority, per-host-call checks, limits and production validation remain required.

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

## DMI-004 tested decision — 2026-10-12

**GO for the read-only Component Model boundary; NO-GO for unsafe extensions or production integration.** The isolated [spike and reproducible evidence](../research/wasmtime-spike.md) bind a WIT `demi:spike@0.1.0` world using Wasmtime 49.0.2, run a host-granted fixture read, and reject missing filesystem/network/environment/process imports, incompatible ABI version/export, malformed bytes, excess initial memory and growth, and excess table elements and growth. Fuel bounds an infinite loop; independent epoch ticks permit async yielding so an outer wall-clock timeout and task abort terminate a noncooperative guest; a separately bounded async host import times out. A current-thread runtime test aborts during an instrumented host async wait while another task makes progress. Nine tests, strict Clippy, fmt and build passed on Rust 1.96.1. This current stable Wasmtime needs Rust >=1.96, so it remains in a separate Cargo workspace; the independent kernel's 1.89 MSRV was unchanged; the later application/provider boundary uses Rust 1.96. No WASI linker or ambient authority is supplied.

This proves **API feasibility**, not safe arbitrary plugins. Async cancellation cannot roll back host work; synchronous blocking imports, compilation limits, cumulative concurrency/RSS, path confinement, authenticated per-call grants/revocation, durable effect classification, full dependency audit and native fallback remain gates. Unsafe guest imports still need durable effect/path/permission validation; DMI-007/009/010 supply historical native evidence, not an obligation to retain their superseded native approval policy. Pin/review a maintained patch and recheck licenses/advisories at production adoption.
