# DMI-022 — Wasm input/editor adapter

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-021](DMI-021-host-neutral-ui-contract.md), [DMI-037](done/DMI-037-conversation-tree.md), [DMI-041](done/DMI-041-slash-command-discovery.md)
- **Design:** [extension requirements](../research/extension-requirements.md), [ADR-0003](../decisions/0003-wasm-capability-boundary.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md)

## Deliver

Add a versioned input component interface for normalized key/text/focus/cancel events, editor text/selection operations and named configurable actions. Kernel/frontend keeps application-level actions and ownership of terminal input, including the leading-slash command picker and conversation-tree entry/dismissal gestures. Guests cannot block hot input paths or read unrelated UI state.

## Acceptance

- Component registration/replacement and disable/shutdown restore the previous editor exactly once; stale-generation input callbacks are rejected.
- Input handling is async/nonblocking with bounded event queues and explicit cancellation.
- App commands remain reachable in every mode; completion key ownership and the double-Escape tree gesture coexist with editor/modal dismissal; unavailable keyboard/UI behavior is documented and testable.
- Native default editor remains a fallback if component fails or is disabled.

## How to test

WIT fixture tests for insert/update/selection/action/focus/cancel, overflow/backpressure, guest timeout, reload cleanup and shortcut collisions. Run contract under Ratatui and alternate frontend; confirm no raw terminal writes from guest.
