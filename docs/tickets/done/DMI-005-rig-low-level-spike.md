**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence. The Rig spike source and CI lane have been retired; retained research is in [Rig spike research](../../research/rig-spike.md).

# DMI-005 — Rig low-level provider spike and decision gate

- **Phase / priority:** 1 MVP gate / P1
- **Status:** Done — low-level Rig candidate accepted, 7 passing loopback tests; [decision and evidence](../../research/rig-spike.md)
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md)
- **Design:** [ADR-0004](../../decisions/0004-dependency-reuse-and-rig-gate.md)

## Deliver

Time-box one candidate Rig version against one configured provider. Inspect and exercise its low-level provider API only; do not wrap its agent runner or let it own turns, transcripts, retries, tools or persistence. Compare with a narrow direct adapter if needed.

## Acceptance

- Show typed partial text and tool-call streaming, tool-result conversion, stable IDs, usage, structured error, cancellation/deadline and a controllable retry policy.
- Demi can persist invocation intent before call and owns final transcript/result commit.
- Test confirms no hidden retries or model/tool loop; document provider/model/version and limitations without storing credentials.
- Record adopt/reject recommendation. If any required property is missing or opaque, select a direct adapter; no unresolved spike may block [DMI-006](DMI-006-verified-streaming-provider.md).

## How to test

A small executable/integration test with mock or low-cost provider responses: text stream, tool-call/result round-trip, cancellation and forced error. Capture sanitized evidence and pin exact dependency/API version in the decision record if adopted.
