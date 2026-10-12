# DMI-026 — Helix-style modal editor component

- **Phase / priority:** 3 Extensibility / P2
- **Status:** Planned
- **Depends on:** [DMI-022](DMI-022-wasm-input-adapter.md)
- **Design:** [extension requirements](../research/extension-requirements.md)

## Deliver

Use the input component contract to provide an optional Helix-inspired Insert/Normal/Select editor workflow, search/selection edits, configurable actions and safe restoration. This is an example parity component, not a kernel feature.

## Acceptance

- Insert/Normal/Select transitions, movement, selection and search behavior are documented and keyboard-accessible.
- Unbound printable keys in modal mode do not leak into prompt; app-level navigation/cancel still works; Escape behavior is layered and deterministic.
- Disable/reload/shutdown restores previous editor and text exactly once.
- Tool-row navigation is exposed only when frontend supports it and never depends on private transcript probing.

## How to test

Behavioral input tests for all modes, slash-command input, shortcuts, focus, selection, search, Escape layering, restore/reload and narrow viewport. Run on both Ratatui and alternate frontend; unsupported affordances must fail gracefully.
