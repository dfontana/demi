# DMI-020 — Wasm provider streaming world

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-006](done/DMI-006-verified-streaming-provider.md), [DMI-019](DMI-019-versioned-wit-tool-host.md)
- **Design:** [ADR-0003](../decisions/0003-wasm-capability-boundary.md), [ADR-0004](../decisions/0004-dependency-reuse-and-rig-gate.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md)

## Deliver

Define and implement a separate versioned WIT provider world mapping to Demi's normalized streaming API. Host mediates network/provider identities, credentials, request limits and usage. The component does not own retries, context assembly or transcript persistence. ADR-0005's trusted native tool authority does not extend to this guest world; provider identity, credentials, network access, and effect handling remain host-mediated and explicitly scoped.

## Acceptance

- Provider component can emit typed text/tool-call/usage/error events with backpressure and stable request/call identity.
- Secrets are passed only as host-mediated scoped requests/handles; raw credentials never enter guest config, mailbox, event or logs.
- Host cancellation/deadline/resource limits work and ambiguous request completion follows the effect ledger.
- Native provider adapter remains usable as fallback; ABI update/component revocation blocks future requests.

## How to test

Mock provider component tests for fragmented streams, malformed event, blocked guest, cancellation, budget/limit exhaustion, credential non-disclosure and host restart with unresolved request. Compare normalized transcript output with the native adapter contract suite.
