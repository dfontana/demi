**Archive note:** Done for the contextual slash picker and ordinary TUI integration within this ticket's bounded contract. DMI-015's integrated workflow and remaining MVP tickets are still open; this is not acceptance of the full redesign.

# DMI-041 — Contextual slash-command discovery

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** Done — accepted contextual picker and ordinary TUI integration within this ticket's bounded contract
- **Depends on:** [DMI-014](DMI-014-client-command-event-api.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../../ARCHITECTURE.md)

## Deliver

Add a command popover above the input only when `/` is the first input character. A slash in ordinary prose never opens it. Filter/search currently available commands and show concise descriptions and argument hints. Tab or Enter on a highlighted item inserts it into the editor; execution requires a later explicit submission. Browsing suggestions never executes or cancels an action.

Provide contextual key handling: while completion is open it owns Tab/arrows; dismissal cannot accidentally cancel work or enter transcript history navigation. Define literal leading-slash entry, unknown-command behavior, filtering/matching, duplicate command/template/skill names, and selection dismissal. Include implemented built-ins, skills, and prompt templates only when available. Future commands appear when delivered, not as placeholders; do not expose `/code`, `/fanout`, or `/spawn` as product entry points. Reserve the host-owned double-Escape gesture so completion cannot consume it; verify full tree/editor/modal layering when DMI-037 is delivered, without depending on that implementation here.

This ticket is deliberately independently startable against the existing command catalog and input APIs. Later work can register new available commands (including direct-work and optional `/compact`) without blocking the picker implementation or advertising unavailable behavior.

## Accepted bounded implementation — 2026-10-19

The picker is integrated with ordinary TUI input and the current mode/input target: it offers available slash commands contextually, supports filtering and selection, and inserts the highlighted command for later explicit submission rather than executing it. The replacement TUI starts paused; input or `/resume` activates the visible conversation, and `/direct` is a session-only role change. The delivered path removes `/code`, `/fanout`, and `/spawn` parser entry points along with the retired TUI workspace/process flags; browsing the picker does not execute a command. Input-unit and real Unix PTY tests passed at first-wave checkpoint `949dfedd0c6cec181fc5ccda15f11177839f73f2` (`vwouxxmz`), as part of parent-observed Rust 1.96.1 formatting, strict workspace Clippy, **606 workspace tests passed / 17 ignored**, build, and PTY smoke. Rust 1.89.0 `demi-core` passed **254 tests**; results are recorded in `/tmp/demi-redesign-validation-new/results.json`.

Fresh Sol adapter review round 2 included the ordinary TUI integration and reported no TUI findings. This is a scoped statement about the picker/TUI integration, not a CLEAN verdict for the separate DMI-035/036 adapter review or the entire redesign. DMI-015 and the other MVP tickets remain open. No live provider, credentials, external network, real user data, or macOS execution was used; no macOS parity is claimed.

## Acceptance

- Popover appears only for a leading `/`; prose containing `/` does not summon it.
- Search/filter, description/argument display, stable highlighted selection, Tab/Enter insertion, explicit subsequent submission, and literal slash input are deterministic.
- No action executes, cancels, grants authority, or changes worker state merely by opening, filtering, highlighting, or dismissing the popover.
- Tab/arrows/Escape behavior composes with current editor input, dialogs, and worker controls without accidental history navigation or cancellation; the picker leaves the reserved double-Escape gesture available for DMI-037 integration.
- Catalog contains only currently implemented and available built-ins/skills/templates; collisions and unknown names have a documented outcome. Removed `/code`, `/fanout`, and `/spawn` are not reintroduced.
- DMI-040 skills/prompts are now available through the contextual picker within that ticket's bounded scope; future commands such as DMI-038 `/compact` can still be registered independently.

## How to test

Use TUI input fixtures for first-character detection, prose slashes, filtering, insertion vs execution, literal slash, unknown names, collisions, key ownership, dismissal, dialog/editor Escape layering, reserved double-Escape delivery, unavailable commands, and no side effects. No provider/network is required.

## Non-goals

No command-specific execution semantics, general scripting language, hidden action execution, replacement for the conversation tree, or dependency on not-yet-delivered skill/compaction features.
