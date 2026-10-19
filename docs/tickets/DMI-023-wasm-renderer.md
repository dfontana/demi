# DMI-023 — Wasm semantic application view and tool-result renderers

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-021](DMI-021-host-neutral-ui-contract.md)
- **Design:** [extension requirements](../research/extension-requirements.md), [ADR-0003](../decisions/0003-wasm-capability-boundary.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md)

## Deliver

Implement the versioned Wasm semantic-view world so a component can replace the **whole application presentation and action flow**, not only individual tool rows. Supply bounded typed snapshots/events for root/child navigation, agent state, transcript/mail activity, progress, tool calls/results, errors, and user-choice/dialog state; receive a complete semantic view tree and named actions. Represent only decisions that exist in the active host contract: do not reintroduce per-operation approval for ordinary native file/shell work. Keep tool execution independent from rendering. Tool-result renderers are a sub-capability with stable call ID, arguments, queued/running/partial/final/error status, structured details and expansion state. The guest returns semantic view data; the frontend host handles layout and paint. Themes and richer prompt templates do not satisfy this ticket.

## Acceptance

- A component-backed full view can render and navigate the core app workflow (agent list/selection, transcript, status/progress, available actions, applicable user-choice dialogs, and errors) from host snapshots/events without depending on native per-view business logic. It does not reintroduce per-operation approval for ordinary native file/shell actions.
- Renderer can display a restored call even if original tool registration is missing.
- Partial updates re-render without re-running the tool; failures retain bounded arguments and useful diagnostics.
- Width/resize invalidation, expansion and full-view/native fallback are defined. An implementation that only changes tool rows, colors/themes, or prompt text does not pass full-view acceptance.
- Guest cannot emit terminal escape sequences or block render; panic/invalid output falls back to plain text.

## How to test

Fixture tests replace the full semantic application view and exercise agent navigation, transcript/mail, status/progress, applicable user-choice dialogs/actions, errors, and restored tool results in both frontends. Also test partial/error/unknown-tool rows, narrow widths, resize, malformed/oversized output, cancellation and guest timeout. Assert rendering performs no tool invocation; guests cannot paint terminal output; native/plain fallback remains usable.
