# DMI-038 — Automatic branch-relative context compaction

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** Planned
- **Depends on:** [DMI-012](done/DMI-012-context-search-compaction.md), [DMI-033](done/DMI-033-model-pool-and-session-defaults.md), [DMI-037](DMI-037-conversation-tree.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Automatically compact model context as it approaches the selected model's usable context budget, without requiring users to author summary files or relying on an arbitrary tiny fixed message window. Preserve the original transcript/tree unchanged. Summaries are nonverbatim, source-bound, branch-relative model context; they are not original evidence, proof of tool success, or a filesystem checkpoint. Summarization may consume provider usage and must be visible as such.

Provide optional user-invoked `/compact` with focused instructions as a discoverable action once available. Preserve exact sources/ranges, summary generation/model metadata where available, and active-branch ancestry so compaction cannot import abandoned branch content. Automatic and user-requested compaction must leave complete original history inspectable.

## Acceptance

- Context compacts automatically against the selected eligible model's context budget, retaining a useful recent suffix and source-bound summary without a fixed tiny rolling window.
- Original transcript messages/events and branch topology are unchanged; summary context is clearly nonverbatim and scoped to the correct active branch/source range.
- A branch fork cannot inherit summaries or messages outside its ancestry. Existing branch summaries remain available for their originating branch.
- Long context, low-budget models, interrupted summarization, unavailable summarizer, and repeated compaction produce explicit bounded behavior without dropping unrepresented recent content silently.
- Optional `/compact` applies focused user instructions, preserves provenance, and is exposed only after the action exists; it does not become a requirement for normal use.
- Provider cost/use is not represented as a guaranteed monetary cap.

## How to test

Use deterministic summarizer/provider fixtures with long and short histories, branch forks, exact source boundaries, context limits, unavailable/error/interrupted compaction, reopen, and repeated automatic/manual requests. Assert original transcript/tree equality and active-branch-only projection. No live provider, credentials, or real workspace is used.

## Non-goals

No transcript deletion/purge, rewriting original evidence, summary-file requirement, fixed tiny message window, filesystem checkpoint, provider-usage guarantee, or integration dependency on the slash-picker implementation.
