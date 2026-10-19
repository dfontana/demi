**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-006 — One real provider with verified streaming

- **Phase / priority:** 1 MVP / P0
- **Status:** Done — opt-in OpenAI/Rig adapter, schema-v3 results and 14 local transport tests; [evidence/limits](../../research/provider-adapter.md). No live-provider test run.
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-005](DMI-005-rig-low-level-spike.md), [DMI-007](DMI-007-effect-ledger-crash-matrix.md)
- **Design:** [Architecture](../../ARCHITECTURE.md), [ADR-0004](../../decisions/0004-dependency-reuse-and-rig-gate.md)

## Deliver

Implement one provider adapter behind a Demi-owned typed streaming protocol. Use the Rig result only if its gate passes; otherwise use a focused native client. Keep credentials out of logs/DB, and keep provider retries explicit. Normalize model-proposed tool/control calls, including stable call IDs, without executing or authorizing them in the adapter. Host implementations of model-directed agent operations are delivered under DMI-011; this ticket does not add real workspace/tool effects.

## Acceptance

- Reassemble text and structured tool/control-call deltas by stable call ID; distinguish partial progress from committed final response and preserve call/result identity across a turn.
- Persist selected provider/model, request/run identity, usage and structured terminal error with secret-safe fields.
- Cancellation/deadline reaches the adapter; late response is rejected by kernel fencing. Retry is not implicit and warns that cost may duplicate.
- Tests cover fragmented chunks, interleaved tool/control calls, malformed stream, network error, cancellation, provider timeout and shutdown; transcript is correct after restart. Provider adapter never directly spawns agents, routes messages, requests user input, or bypasses the kernel.

## How to test

Mock HTTP/SSE or provider transport for deterministic tests; optionally run an explicitly configured opt-in smoke test. Default CI must not need a live API key. Run stream reconnection/fault tests without logging raw authorization headers or secret response fields.
