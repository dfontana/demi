# Demi architecture

This is the project decision record for implementation direction. For the current slice's exact Rust API and behavior, see [BOOTSTRAP-CONTRACT.md](BOOTSTRAP-CONTRACT.md); its scripted provider and CLI are scaffolding, not product claims. Planning and next work are indexed in [ROADMAP.md](ROADMAP.md). Decisions are recorded in [`decisions/`](decisions/).

## Current foundation: what exists

The application currently implements the scripted foundation. Independent, non-production [Wasmtime](research/wasmtime-spike.md) and [Rig](research/rig-spike.md) experiments have passed their MVP feasibility gates; neither is a workspace/runtime dependency yet. Keep these facts distinct from the target design:

- `demi-core::Store` persists roots/children, commands, messages, mail, agent/run state, events and root-scoped FTS. Commands are idempotent by command ID; run completions are fenced by run ID/generation. The event stream is an audit/replay cursor, **not** a guarantee that all projections can be rebuilt from events.
- `Runtime` runs a deterministic scripted provider, not an LLM. There is no tool invocation/effect ledger, model-directed delegation toolset, Wasm runtime, real provider, or workspace/process capability.
- The store has no authorization principal or capability-grant model. Its limited sender check rejects an agent `source_id` from a different root; that is a same-root routing constraint, not authorization. Supplying a target ID is not proof of permission, and the foundation is not a security boundary against an untrusted caller.
- A child completion is recorded as a parent mailbox/transcript notification with no trigger. It neither wakes nor automatically runs the parent. Foundation notifications do not create ping-pong turns.
- The runtime admits at most `max_workers` child turns and one root turn at a time in a separate slot. This protects a root turn from child-slot saturation, but does not run multiple root turns concurrently or guarantee progress if the root/provider or shared store is blocked. UI controls are store commands, not a reserved worker.
- Agent states such as `ready`, `running`, and `needs_attention` describe the current run lifecycle; they are **not** a per-effect ledger. Recovery marks an interrupted scripted turn for attention. See [BOOTSTRAP-CONTRACT.md](BOOTSTRAP-CONTRACT.md) for exact behavior.

## Product shape and target boundaries

Demi is a local-first Rust coding agent: a durable, provider-neutral agent kernel with replaceable frontends and capabilities. The eventual Wasmtime Component Model/WIT boundary covers tools, providers, input/editors, semantic application views, tool-result renderers, UI interactions, and skill/resource sources. The host remains responsible for durable state, authorization, scheduling, and effect policy. Native implementations are acceptable early adapters and safety fallbacks; they must not couple the kernel to Ratatui, a provider SDK, a shell, or an extension ABI.

The intended sequence is **Foundation → MVP → Self-host → Full extensibility**. Foundation proves persistence and responsive control; MVP adds a real provider, audited coding tools, and bounded model-directed delegation; Self-host validates the workflow on Demi itself; Full delivers portable components and a replaceable semantic frontend. The foundation currently implements none of the later-stage capabilities. See the gated [roadmap](ROADMAP.md).

### Kernel and clients

- **Kernel owns truth.** The target kernel assigns IDs and event order, validates commands, authorizes callers, schedules turns, owns transcripts/mailboxes, fences late work, and commits observed outcomes. Only the first scripted subset exists today; authorization and the effect ledger are planned, not implemented.
- **Frontend owns interaction, not agent state.** Ratatui is the first client. Later clients use the same command/snapshot/replay API. The UI should remain responsive while providers, tools, and child agents wait. The local user can navigate to, inspect, steer, or cancel authorized agents without interrupting another agent's work.
- **Provider and tool calls are effects outside transactions.** The target worker receives a frozen input and durable invocation identity, calls outside SQLite transactions, then submits a generation-checked result. Streaming progress may be transient; final state is committed before it is reported as durable. The current scripted runtime has no general invocation ledger.
- **SQLite is the single-process durable store.** Agents are records and bounded in-process tasks, not subprocesses. One process owns a file-backed DB at a time. Use WAL, short transactions, FK constraints and migrations. Persisted events support audit/replay by cursor; they are not currently a general event-sourced rebuild contract. See [ADR-0002](decisions/0002-durability-and-effects.md).
- **Authorization is a planned kernel responsibility.** The MVP must introduce a trusted caller identity and scoped grants; an agent ID supplied in a request is not itself authority. The initial deployment remains single-user/local, not multi-user hosting. Current same-root mail validation is not an ACL.
- **Extensions have no ambient authority.** Wasm guests should receive versioned WIT imports and explicitly granted capabilities; the host checks every call. Start by proving one read-only tool component with mediated access and no ambient filesystem/network/process/WASI access. This boundary is not implemented yet. See [ADR-0003](decisions/0003-wasm-capability-boundary.md) and [SECURITY.md](SECURITY.md).

### Data, turns, and effects

The current model in [`crates/demi-core/src/model.rs`](../crates/demi-core/src/model.rs) establishes `Agent`, `Command`, `Receipt`, `Message`, `Mail`, `Event`, `Snapshot`, and a fenced `Work` token. Keep public types provider-, UI-, and Wasmtime-neutral. As later capabilities are built, add explicit caller/principal, grant, run/turn/invocation IDs and schema versions; do not smuggle authority in display names or free-form payloads.

For the target kernel, a mutating command carries an idempotency key and authenticated caller context. In one short transaction, the kernel validates/authorizes it, updates durable state and appends its event(s), messages/mail and searchable projection as applicable. The receipt means *accepted durably*, not finished. A repeated key with equal content returns its receipt; changed content under that key fails. The current store has command IDs but no caller principal or authorization policy.

A claim creates a run ID, freezes context, and records the agent's current fencing generation; the current store does not increment that generation at claim time. It commits run intent before external work starts. No model, tool, guest, approval prompt, or process call holds a DB transaction. Completion compares the active run and generation; stale completions cannot write. Cancellation is persisted and fences late work; it cannot roll back an external effect. The foundation has run state and recovery but no staged invocation ledger. The MVP effect ledger must classify ambiguous provider/tool calls as `needs_attention` rather than replaying them blindly. No exactly-once external-effect guarantee is possible.

Serialize turns per agent. Bound global and per-parent concurrency, queue depth and recursion. A separate root slot is useful but does not promise concurrent root turns or unlimited root progress. The MVP gives the model explicit `spawn_agent`, `await_agent`, `message_agent` and `request_input` operations. For suitable coding requests, the root follows a delegation-first policy: start with one bounded delegated subtask before implementing locally. The user may explicitly request bounded sibling fan-out; quotas still apply, and recursive child fan-out is denied unless separately granted. A parent awaiting a specific child is durably parked without occupying a worker; the child's terminal result is delivered once and wakes that waiting parent once. Non-awaited notifications/messages do not autonomously trigger turns, and duplicate notifications cannot create echo loops. This is planned MVP behavior, not foundation behavior.

Conversation search is for retrieval, not automatic prompt assembly. The target model context is an explicit, versioned projection of the active transcript/mail plus pinned instructions and approved summaries. Compaction summaries reference preserved source ranges. Search hits and abandoned branches do not silently become model context. The current scripted provider consumes its frozen messages/mail directly and has no compaction/context projection system. SQLite FTS/search, retention, and migration/restore behavior must be tested.

## Adapter and component strategy

1. **Foundation:** validate the scripted durable core and responsive TUI; do not mark this milestone complete until the parent validates implementation and tests.
2. **MVP gates:** run an early read-only Wasmtime component spike against fixtures with mediated host imports and resource limits. In parallel, run the bounded Rig low-level provider spike. Neither a real unsafe tool nor production Wasm API is implied before these gates.
3. Implement one native provider adapter behind Demi's typed streaming protocol. Verify streaming, tool-call normalization, usage, cancellation, errors, recovery and model-directed agent-control calls. The provider proposes calls; the kernel authorizes and executes them.
4. Add audited native safe tools and approval-gated mutations using the same host policy intended for guests. Deliver and test bounded delegation, await/wakeup, messaging and request-input as part of MVP.
5. **Self-host:** complete a human-operated dogfood workflow on Demi and measure install/runtime/restore behavior before full extensibility.
6. **Full:** stabilize versioned WIT worlds incrementally: tool host and authoring kit, provider streaming, host-neutral UI interactions/input, a full semantic application-view world, result renderers, and skill/resource loading. Every unsupported or failed guest path has a native/plain-text fallback and actionable diagnostics. In-flight calls pin component version and grant; revocation is checked at every host call.

Rig remains optional. Adopt it only if its low-level API exposes typed streaming and tool calls, cancellation/deadlines, usage and structured provider errors without hiding retries or owning Demi's run loop. Otherwise implement the narrow adapter directly. Details: [ADR-0004](decisions/0004-dependency-reuse-and-rig-gate.md).

## Planned client and full semantic frontend

A host-owned client API should cover commands (`create`, `spawn`, `send`, `steer`, `cancel`, `retry`), model-directed delegation/await/message/request-input, snapshots/listing/search, and events replayed after a monotonic cursor with optional live updates. Mutations acknowledge durable acceptance; final results are distinguishable from transient progress. TUI is one client, not the architecture. A local alternative frontend/transport is a later, explicit milestone with authorization tests.

The full UI component boundary is a **semantic application-view world**, not just custom tool rows, themes, or richer prompt templates. A guest view can define the complete user-facing state presentation—agent navigation/list and status, transcript/mail activity, progress, dialogs/approval, errors, and available actions—from bounded snapshots/events. A separate input/action interface maps normalized user intent back to typed host commands. Frontend adapters own platform input, focus, resize, accessibility, terminal bytes or native painting; the component cannot write ANSI or block hot paths. Tool execution and tool-result rendering remain independently replaceable. Unsupported UI returns a defined result; native/plain-text fallback remains available. A frontend is not considered replaceable unless the semantic view can cover the whole application workflow, not merely decorate the native UI.

## Not in the foundation / open by ticket

Real providers, model-directed delegation tools, real workspace mutation, shell, Wasm production runtime, RPC/alternate frontend, MCP, marketplace/package installation, Helix-style input, Todo extension, and full frontend/component parity are **not** part of the scripted foundation. Their order and gates are in the [roadmap](ROADMAP.md). No remote/multi-process scheduler, distributed exactly-once semantics, arbitrary guest WASI, or unconstrained automatic child fan-out is planned absent a separate decision.

## Design references

The source research is retained in [`research/architecture-review.md`](research/architecture-review.md) and [`research/extension-requirements.md`](research/extension-requirements.md). Those documents explain evidence and requirements; this document and accepted ADRs state Demi's direction. The bootstrap contract is temporary implementation guidance and must be updated or superseded deliberately as public APIs evolve.
