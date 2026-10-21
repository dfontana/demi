# DMI-038 — Automatic branch-relative context compaction

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** **Done (2026-10-22) within bounded scope.** Automatic and focused compaction, source-bound branch projection, and retained maintenance admission/join behavior are implemented and accepted in the consolidated source batch.
- **Depends on:** [DMI-012](DMI-012-context-search-compaction.md), [DMI-033](DMI-033-model-pool-and-session-defaults.md), [DMI-037](DMI-037-conversation-tree.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../../decisions/0002-durability-and-effects.md), [Architecture](../../ARCHITECTURE.md)

## Delivered contract

- Automatic preparation uses the selected task model's configured context metadata, not a mutable default. `Provider::context_budget_bytes` uses a bounded byte/token heuristic (3 bytes/token × 60%, capped at 48 KiB; absent metadata uses the existing 48-KiB envelope fallback). Tool schemas and host guidance count. This is not verified provider token capacity or a monetary limit.
- Automatic compaction keeps exact original source IDs/hash, branch ancestry, summary model/usage metadata where reported, a useful recent suffix, and complete latest tool exchanges. Summaries are explicitly nonverbatim and never rewrite messages, results, branches or effects. Out-of-ancestry content and abandoned branches do not enter the selected projection. No unrepresented recent content is silently dropped; unsatisfiable bounds fail explicitly.
- Summarization uses ordinary provider plumbing through a tool-free `Provider::summarize` response. Provider intent and exact frozen source are persisted before waiting; actual selection, response/usage and Unknown observations remain attributable. Invalid/fenced summaries do not replace the prior selection. The scripted fixture is clearly labeled non-semantic and makes no network call.
- A retained `ContextPreparation` worker keeps the frontend/runtime responsive while projection or summarization waits. No ordinary provider invocation is inserted/Started until joined preparation succeeds and run/generation is rechecked. Focused maintenance is not a user-goal run: it does not take queued user input, invent a task result, or create ordinary native/billing work. Worker holds remain through Stop/Wait/shutdown and are released only after join; failed fencing cannot select late output. Reopen does not infer liveness from a receipt or replay an ambiguous summary.
- `/compact [FOCUSED INSTRUCTIONS]` is an explicit, discoverable action. Focused maintenance is bounded to an eligible existing idle task at a nonzero task epoch, sufficient history, and no queued triggering input/unresolved target invocation. Unsupported epoch-zero/new-fork or queued-Ready cases reject before mutation/provider intent; later explicit input remains executable in the same Runtime. A previously accepted maintenance reservation can drain under exact Wait identity; Stop cannot activate another branch until its retained workers join.
- Source, summary output and iteration work have explicit finite bounds. They may reject histories that cannot fit; they do not purge or rewrite original messages. Reported usage is visible where available; no dollar ceiling is implied.

## Acceptance

- Automatic compaction follows the selected eligible model's configured budget heuristic, keeps a useful source-bound recent suffix and fails explicitly on unavailable/invalid/non-fitting summaries.
- Branch forks cannot inherit out-of-ancestry messages or selected summaries; exact originals, tree topology, tool pairs and old observations remain unchanged.
- Focused `/compact` is optional, branch-fenced and unsent until explicit submission; it cannot consume queued user work or terminate the supervisor on epoch-zero conversations.
- Stop retains affected maintenance workers through join. Wait can drain only the exact accepted reservation/branch epoch/task attempt; no unclaimed work is activated by persisted receipts, paused state, or reopen.
- Crash/reopen never replays ambiguous summarizer work or attributes queued user input/results to a maintenance run.

## Review and validation evidence

DMI-038 was included in one consolidated review of DMI-037/038/039/042, with three broad rounds. Round 1 found MEDIUM queued-input stranding and epoch-zero supervisor termination; round 2 found MEDIUM premature Stop activation before join and a Wait/unclaimed-maintenance deadlock. All four findings were reproduced and fixed. Round 3's only finding was a separate LOW recovery activity-label issue (DMI-039); it was closed by a fix and narrow verification. The historical round-3 **CHANGES_REQUIRED** verdict remains unchanged; no full consolidated round was CLEAN. See [STATUS review history](../../../STATUS.md#consolidated-dmi-037-042-acceptance-2026-10-22).

The final frozen source passed the six parent-observed Linux checks and 20 targeted rounds / 1,020 executions; see [complete evidence and counts](../../../STATUS.md#current-acceptance-and-validation). Focused suites include automatic compaction, maintenance activation/retention, actual TUI `/compact`, crash/reopen and synchronization regressions. Those checks are component evidence and do not replace DMI-015.

No live provider, credentials, external network, real user data, dependency/schema migration, macOS parity, sandbox, rollback, or hard joined-OS deadline is claimed. Original history remains the evidence; context budget is heuristic.

## Non-goals

No transcript deletion/purge, rewriting original evidence, fixed tiny rolling window, manual summary-file requirement, filesystem checkpoint, provider-usage guarantee, exact token accounting, or dollar cap.
