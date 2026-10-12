# DMI-021 — Host-neutral UI, dialogs and actions

- **Phase / priority:** 3 Extensibility / P0
- **Status:** Planned
- **Depends on:** [DMI-014](DMI-014-client-command-event-api.md), [DMI-016](DMI-016-alternative-frontend.md), [DMI-019](DMI-019-versioned-wit-tool-host.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Define frontend-neutral UI interactions and whole-application semantic view records: agent navigation, transcripts/mail activity, progress, status, errors, dialogs/approval, configurable named actions, focus/cancel, and explicit unavailable-UI outcomes. Ratatui and the alternative frontend implement the contract; Wasm guests can provide the complete semantic presentation/action model through DMI-023, but never render terminal bytes. A tool-row renderer, theme, or prompt template alone is not frontend replacement.

## Acceptance

- A component can request a host dialog/approval and receives typed accepted/declined/cancelled/unavailable results.
- Frontends preserve backend permission checks; dialog response is scoped to exact action and cannot authorize changed parameters.
- Semantic content has bounded size and a plain-text fallback. App-level navigation/control remains accessible while extension input is active.
- No frontend-specific object, ANSI escape or terminal width is part of the stable WIT/UI model.

## How to test

Run the same scripted dialog/action workflow under Ratatui and headless frontend. Test declined/unavailable/cancelled dialog, malformed action, oversized view, keyboard fallback and stale approval response after run cancellation.
