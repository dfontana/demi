# DMI-042 — TUI-first CLI and legacy workflow retirement

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Planned
- **Depends on:** [DMI-031](done/DMI-031-native-tool-trust-policy.md), [DMI-032](done/DMI-032-emissary-delegation-and-advisors.md), [DMI-033](done/DMI-033-model-pool-and-session-defaults.md), [DMI-034](done/DMI-034-jj-workspace-coordination.md), [DMI-035](done/DMI-035-native-file-tools.md), [DMI-036](done/DMI-036-unix-shell-and-output-artifacts.md), [DMI-037](DMI-037-conversation-tree.md), [DMI-038](DMI-038-automatic-context-compaction.md), [DMI-039](DMI-039-interruption-recovery-ui.md), [DMI-040](done/DMI-040-lazy-skills-and-prompts.md), [DMI-041](done/DMI-041-slash-command-discovery.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Make the public product TUI-first: retain launch/resume and essential configuration options, not a headless runner or flat database-administration API. As usable TUI replacements land, retire the normal public CLI `demo`, `context`, `search`, `resources`, workspace grant/check/registration, review/dispatch, `close-*-call`, and raw effect/recovery/reconciliation workflows. Put agent/transcript navigation, model/session defaults, task/work status, meaningful execution history, skill/prompt selection, and interruption decisions in the TUI. Internal storage, search, effect machinery, and developer diagnostics may remain where needed.

The MVP explicitly accepts breaking changes: old CLI/API/database/config compatibility, compatibility shims, migrations, and old-schema conversion are not deliverables or acceptance gates. Unsupported older state may be rejected with fixed, useful guidance that new disposable state may be required. Never automatically delete user files/databases or reinterpret old approvals/grants as authorization under the replacement policy. Preserve same-version paused-reopen, durable outcome/provenance, fencing, and no-blind-replay guarantees; this is restart correctness, not migration.

## Acceptance

- Normal launch/resume and essential database/provider/model configuration remain usable; no new headless runner or flat DB administration API is added.
- The TUI provides the intended launch/resume, conversation, configuration, work-status, resource, and recovery paths; obsolete CLI commands/APIs need not preserve their old syntax or behavior.
- No old-database/config migration, conversion, or backward-compatibility gate is required. Unsupported older state may require new disposable state, but is never automatically deleted; old approvals/grants never become new authorization. Same-version reopen preserves known evidence and never auto-approves or replays ambiguous effects.
- Legacy public command surface is removed from normal discovery/help only at the appropriate dependency-ready point. Necessary internal durable mechanisms and safe developer diagnostics are not deleted gratuitously.
- CLI/TUI tests cover launch/resume, essential configuration, paused recovery, tree navigation, resources/skills, history/status, and no provider/tool execution merely on same-version reopen. Old-schema upgrades and retired-command compatibility guidance are not required.
- No live provider, credentials, external network, or real-user database/workspace is used for implementation tests.

## How to test

Use disposable current-version database/config fixtures and crash/reopen scenarios to verify the replacement workflow and same-version durability, paused recovery, provenance, and fencing. Do not build or test old-schema conversion as an acceptance gate. Verify unsupported-format handling never deletes user files/databases or promotes old approvals/grants to authority. Use no actual user data.

## Non-goals

No daemon/headless product mode, general database admin API, legacy migration/compatibility shim, silent approval/grant promotion, automatic effect replay, or deletion of durable effect machinery needed for same-version correctness.
