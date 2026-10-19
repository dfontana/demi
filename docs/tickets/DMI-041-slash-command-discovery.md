# DMI-041 — Contextual slash-command discovery

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** In progress
- **Depends on:** [DMI-014](done/DMI-014-client-command-event-api.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Add a command popover above the input only when `/` is the first input character. A slash in ordinary prose never opens it. Filter/search currently available commands and show concise descriptions and argument hints. Tab or Enter on a highlighted item inserts it into the editor; execution requires a later explicit submission. Browsing suggestions never executes or cancels an action.

Provide contextual key handling: while completion is open it owns Tab/arrows; dismissal cannot accidentally cancel work or enter transcript history navigation. Define literal leading-slash entry, unknown-command behavior, filtering/matching, duplicate command/template/skill names, and selection dismissal. Include implemented built-ins, skills, and prompt templates only when available. Future commands appear when delivered, not as placeholders; do not expose `/code`, `/fanout`, or `/spawn` as product entry points. Reserve the host-owned double-Escape gesture so completion cannot consume it; verify full tree/editor/modal layering when DMI-037 is delivered, without depending on that implementation here.

This ticket is deliberately independently startable against the existing command catalog and input APIs. Later work can register new available commands (including direct-work and optional `/compact`) without blocking the picker implementation or advertising unavailable behavior.

## Implementation progress — 2026-10-19

The contextual slash picker is implemented in the current revision, and the TUI exposes its current mode and input target. Parent acceptance/review is still pending; keep this ticket In progress until that evidence is complete. The integrated workflow and DMI-015 gate remain open.

## Acceptance

- Popover appears only for a leading `/`; prose containing `/` does not summon it.
- Search/filter, description/argument display, stable highlighted selection, Tab/Enter insertion, explicit subsequent submission, and literal slash input are deterministic.
- No action executes, cancels, grants authority, or changes worker state merely by opening, filtering, highlighting, or dismissing the popover.
- Tab/arrows/Escape behavior composes with current editor input, dialogs, and worker controls without accidental history navigation or cancellation; the picker leaves the reserved double-Escape gesture available for DMI-037 integration.
- Catalog contains only currently implemented and available built-ins/skills/templates; collisions and unknown names have a documented outcome. Removed `/code`, `/fanout`, and `/spawn` are not reintroduced.
- DMI-040 skills/prompts and DMI-038 `/compact` can be registered later without the picker depending on those implementations.

## How to test

Use TUI input fixtures for first-character detection, prose slashes, filtering, insertion vs execution, literal slash, unknown names, collisions, key ownership, dismissal, dialog/editor Escape layering, reserved double-Escape delivery, unavailable commands, and no side effects. No provider/network is required.

## Non-goals

No command-specific execution semantics, general scripting language, hidden action execution, replacement for the conversation tree, or dependency on not-yet-delivered skill/compaction features.
