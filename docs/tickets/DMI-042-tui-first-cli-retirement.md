# DMI-042 — TUI-first CLI and legacy workflow retirement

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Planned
- **Depends on:** [DMI-031](DMI-031-native-tool-trust-policy.md), [DMI-032](DMI-032-emissary-delegation-and-advisors.md), [DMI-033](DMI-033-model-pool-and-session-defaults.md), [DMI-034](DMI-034-jj-workspace-coordination.md), [DMI-035](DMI-035-native-file-tools.md), [DMI-036](DMI-036-unix-shell-and-output-artifacts.md), [DMI-037](DMI-037-conversation-tree.md), [DMI-038](DMI-038-automatic-context-compaction.md), [DMI-039](DMI-039-interruption-recovery-ui.md), [DMI-040](DMI-040-lazy-skills-and-prompts.md), [DMI-041](DMI-041-slash-command-discovery.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Make the public product TUI-first: retain launch/resume and essential configuration options, not a headless runner or flat database-administration API. As usable TUI replacements land, retire the normal public CLI `demo`, `context`, `search`, `resources`, workspace grant/check/registration, review/dispatch, `close-*-call`, and raw effect/recovery/reconciliation workflows. Put agent/transcript navigation, model/session defaults, task/work status, meaningful execution history, skill/prompt selection, and interruption decisions in the TUI. Internal storage, search, effects, migration, and developer diagnostics may remain where needed.

Define database/state migration and compatibility behavior before removing controls. Existing pending approvals, interrupted effects, registrations, and saved grants must not execute, broaden, or become approved merely because the new policy is selected. Preserve readable errors for retired commands and actionable guidance to the replacement. Remove an old public command only after its new behavior is usable; do not merely hide legacy policy behind a new flag or claim completion before migration works.

## Acceptance

- Normal launch/resume and essential database/provider/model configuration remain usable; no new headless runner or flat DB administration API is added.
- Each retired command family has a delivered TUI replacement before retirement, with a documented compatibility message and no accidental side effect on invocation.
- Old databases reopen through explicit migration/compatibility handling. Pending approvals, grants, interrupted/unknown effects and historical calls remain inert and inspectable; no auto-approval, broadened authority, replay, or loss of known evidence occurs.
- Legacy public command surface is removed from normal discovery/help only at the appropriate dependency-ready point. Necessary internal durable mechanisms and safe developer diagnostics are not deleted gratuitously.
- CLI smoke and TUI tests cover launch/resume, essential configuration, old DB upgrade, retired-command guidance, paused recovery, tree navigation, resources/skills, history/status, and no provider/tool execution during migration.
- No live provider, credentials, external network, or real-user database/workspace is used for migration tests.

## How to test

Build old-schema and current-schema disposable database fixtures containing pending/approved/unknown work, grants, transcripts, summaries, and resource provenance. Reopen/migrate and assert state/outcomes are retained but inert. Exercise each former command family for safe compatibility guidance, and verify its TUI replacement works before removing normal CLI discovery. Use no actual user data.

## Non-goals

No daemon/headless product mode, general database admin API, silent approval/grant migration, automatic effect replay, deletion of durable effect machinery, or removal of controls before replacements are usable.
