# DMI-021 — Host-neutral UI, dialogs and actions

- **Phase / priority:** 3 Extensibility / P0
- **Status:** Planned
- **Depends on:** [DMI-014](done/DMI-014-client-command-event-api.md), [DMI-016](DMI-016-alternative-frontend.md), [DMI-019](DMI-019-versioned-wit-tool-host.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Define frontend-neutral UI interactions and whole-application semantic view records: agent navigation, transcripts/mail activity, progress, status, errors, user choices, configurable named actions, focus/cancel, and explicit unavailable-UI outcomes. Ratatui and the alternative frontend implement the contract; Wasm guests can provide the complete semantic presentation/action model through DMI-023, but never render terminal bytes. Dialogs can handle session worker-limit increases, interruption recovery, or explicit guest/capability decisions; ordinary native file/shell operations do not acquire mandatory per-operation approval dialogs. A tool-row renderer, theme, or prompt template alone is not frontend replacement.

## Acceptance

- A component can request a typed host interaction and receives accepted/declined/cancelled/unavailable results; such a dialog cannot silently authorize changed parameters or expand native/guest authority beyond its contract.
- Frontends preserve backend permission checks; dialog response is scoped to exact action and cannot authorize changed parameters.
- Semantic content has bounded size and a plain-text fallback. App-level navigation/control remains accessible while extension input is active.
- No frontend-specific object, ANSI escape or terminal width is part of the stable WIT/UI model.

## How to test

Run the same scripted dialog/action workflow under Ratatui and the local alternative frontend. Test worker-limit permit/deny and recovery choices, unavailable/cancelled dialog, malformed action, oversized view, keyboard fallback, and stale response after task cancellation. Assert ordinary native file/shell actions do not prompt for per-operation approval.
