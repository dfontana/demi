# DMI-033 — Eligible model pool and session defaults

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** Done — accepted within the bounded model-pool, preset, and assignment-routing contract
- **Depends on:** [DMI-006](DMI-006-verified-streaming-provider.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0004](../../decisions/0004-dependency-reuse-and-rig-gate.md), [Architecture](../../ARCHITECTURE.md)

## Bounded acceptance — 2026-10-19

Accepted after a fresh independent Sol xhigh review returned exact **CLEAN** in round 3, following two test-only fix rounds. The prior report-only CHANGES_REQUIRED verdict and case-insensitive `restore_assignment_pin` finding are retained in the historical review record below; exact assignment-pin restore is now used and the case-regression is covered. The repaired-tree review found no production finding.

Parent validation passed all six checks on Rust 1.96.1 / 1.89.0: fmt, strict workspace Clippy, 655 locked workspace tests (17 ignored), workspace build, Unix PTY smoke, and 274 `demi-core` MSRV tests. Evidence and logs: `/tmp/demi-repair-accepted-validation/`. No live provider, credential inspection, external-network test, real-user-workspace/database, or macOS validation is claimed. This is bounded DMI-033 acceptance, not DMI-015/MVP completion. See the [repair acceptance and remaining work](../../../STATUS.md#bounded-native-repair-acceptance-2026-10-19).


## Deliver

Provide a host-owned snapshot of models Demi can actually use, and explicit configurable **default** and **cheap** presets. Read preset defaults from user configuration at startup. Let the user override either preset for the active TUI session without silently changing saved configuration. This ticket is independent of the emissary/delegation implementation and must work against the current provider/model configuration APIs; do not require a new provider or live catalog service.

Resolve canonical or fuzzy user-requested model identities against the eligible snapshot. Support requested thinking and minimum-context constraints where the selected adapter/model supports them. An explicit model request must be honored exactly within those constraints or receive a clear unavailable/unsatisfied result; never invent a model or silently substitute an expensive fallback. Automatic ordinary delegation uses only the configured default or cheap preset. A session-default change applies to subsequent emissary turns and future workers assigned the default; existing workers keep their chosen model and in-flight requests do not change.

Ranking based on model IDs may be used only as a documented heuristic for relative selection, not measured quality or price. The cheap preset is explicit configuration, not a relative `lower` ranking query. Define fallback behavior for unfamiliar IDs and keep provider support honest.

## Historical implementation/review report — 2026-10-19 (CHANGES_REQUIRED; later resolved)

The finding and CHANGES_REQUIRED verdict below are preserved as issued for that review checkpoint. They are historical, not current: the subsequent bounded acceptance above resolved the finding and passed fresh review/validation.

The eligible model pool, default/cheap presets, durable model pins, per-assignment routing, TUI model controls, and worker/fan-out limit controls are implemented. The combined review history is round 1 (**CHANGES_REQUIRED**, three findings), round 2 (one class finding), and final round 3 (**CHANGES_REQUIRED**, report only), after two fix rounds. The initial launch was usage-limit blocked before a verdict; the user's explicit retry completed it. Earlier exact product-pin routing and notification/context-budget fixes remain fixed.

The remaining **R2 — LOW** finding is in the public `provider/model_pool.rs:789–792` `restore_assignment_pin` API: it still uses case-insensitive `apply_to_selection`. An old `openai/Proto-Pro` pin can silently restore as `openai/proto-pro` when only that differently cased identity is now eligible. Restore must use exact identity and have a case-regression test. `resolve_exact` already rejects this, and the product `RoutedProvider` exact path is fixed and unaffected; do not report the old fuzzy product-route defect as still open. DMI-032's remaining MED finding is recorded in [the shared final-review handoff](../../../STATUS.md#current-unresolved-reviews-and-parent-validation-2026-10-19). Parent tests pass but do not clear these findings or accept DMI-032/033. Keep In progress pending the bounded repair, fresh review, and acceptance evidence.

## Acceptance

- Startup validates configured presets against the actually eligible model pool and reports invalid/unavailable entries without inventing replacements.
- Default and cheap are distinct named choices, overridable for one TUI session and reset on reopen; persisted user configuration is unchanged by a session override.
- Ordinary automatic worker routing uses default/cheap. An explicit user model/thinking/context request is validated against the same registry snapshot and either honored or rejected with actionable detail.
- Changing the session default affects only subsequent emissary turns and future default-assigned workers; existing worker and in-flight model identities remain stable.
- Tests distinguish supported models from unknown IDs and do not treat an ID-derived tier or configured preset as measured quality, cost, or a spending limit.

## How to test

Use deterministic fake provider registries/configurations to cover canonical/fuzzy resolution, aliases/collisions, unknown IDs, unsupported thinking levels, context constraints, default/cheap selection, session override/reopen, and worker pinning. Tests must not inspect credentials, contact a model catalog, or make provider calls.

## Non-goals

No provider expansion, model marketplace, quality/price benchmarking, automatic price accounting, or dependency on DMI-032's scheduler implementation.
