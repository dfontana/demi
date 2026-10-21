# DMI-039 — Paused-session interruption and recovery UI

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** **Done (2026-10-22) within bounded scope.** Paused reopen, guided recovery choices, linked attempts, and explicit outside-directory recovery for blocked managed operations are implemented and accepted.
- **Depends on:** [DMI-007](DMI-007-effect-ledger-crash-matrix.md), [DMI-014](DMI-014-client-command-event-api.md), [DMI-031](DMI-031-native-tool-trust-policy.md), [DMI-032](DMI-032-emissary-delegation-and-advisors.md), [DMI-035](DMI-035-native-file-tools.md), [DMI-036](DMI-036-unix-shell-and-output-artifacts.md)
- **Design:** [ADR-0002](../../decisions/0002-durability-and-effects.md), [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../../ARCHITECTURE.md)

## Delivered contract

- Reopen presents sessions paused and does not schedule provider, tool, ordinary task, or maintenance work. `/recover` opens the guided panel; `/retry` enters the same explicit choice flow instead of blindly replaying an old effect. The panel shows the selected task/operation, state, known observations and uncertainty.
- **Stop** fences work and requests cancellation of tracked workers. It does not claim rollback or guaranteed descendant termination. A stopped task can receive new explicit input without resetting old outcomes.
- **Retry** creates a fresh linked attempt, new task epoch/attempt/run identity, retaining the original operation's uncertainty, evidence, results, and provenance. It warns that effects/billing may have occurred and an old process may still be running. No old invocation/lease is reset, expired, or replayed.
- **Let the agent decide / Investigate** creates a fresh linked worker under ordinary task authority with exact source/task/run/branch/model/directory/operation provenance as bounded untrusted User evidence. It does not copy unmatched assistant calls into executable context or fabricate ToolResults. An explicit execution override affects only the new worker.
- Recovery is fenced by exact branch token, task epoch/attempt, operation and generation; duplicate keys are idempotent and changed/stale requests fail. Receipts mean acceptance, not completion. Old Unknown rows, observations, source results and managed-jj leases remain unchanged.
- If a retained Unknown managed-jj lease or absent durable join proof blocks Retry/investigation in the old directory, the user can open an in-TUI absolute-directory editor for that exact choice, prepare and inspect the canonical target, then explicitly confirm it. Preparation is retained/joined and revalidates path/repository identity at acceptance. Same-repository and linked-workspace targets remain blocked; symlink retarget, missing/nondirectory, and unverifiable jj identity fail closed. This enables new work elsewhere; it does not resolve the old lease or repin the old task.
- Successful Retry/investigation selects the new linked agent and makes the activity indicators ACTIVE before its next provider turn. Stop, rejection, cancellation and dismissal leave a paused session PAUSED. The activity label does not activate work by itself; accepted recovery is durably unpaused and the existing native policy is activated.
- Ephemeral shell-artifact loss does not change a known exit/cancel/timeout to Unknown. Late old results are fenced. Call/result bookkeeping and ordering remain harness-owned; no manual call-ID/evidence repair ritual is required.

## Acceptance

- Same-version reopen is paused and does no external work without explicit user choice/input.
- Retry is a distinct linked attempt and leaves the old Unknown/evidence unchanged; Stop requests cancellation without claiming rollback; investigation acts on explicit provenance-bearing evidence.
- Blocked managed recovery offers explicit in-TUI alternate-directory preparation and confirmation without resetting the old operation/lease or changing its task pin.
- Retained workers and directory preparation are joined before branch activation/cleanup; Wait/Stop and failure paths retain ordering and generation fences.
- Actual-key recovery regressions verify selected target, unpaused durable session and both rendered activity indicators while the new provider is gated; Stop/dismissal/rejected choice remain PAUSED.

## Review and validation evidence

DMI-039 was included in one consolidated review of DMI-037/038/039/042. Round 3 returned **CHANGES_REQUIRED** for the sole LOW activity-label finding after recovery; the bounded fix and a separate narrow independent Sol xhigh verification returned exact **CLEAN** for that finding. This is not a fourth broad review and does not change the preserved round-3 verdict. The complete review chronology and source validation are in [STATUS](../../../STATUS.md#consolidated-dmi-037-042-acceptance-2026-10-22).

Final parent validation and the focused recovery/UI evidence are recorded in [STATUS](../../../STATUS.md#current-acceptance-and-validation). The final source validation is Linux-only. No macOS parity, live provider, credentials, external network, real user database/workspace, schema migration, rollback, sandbox, orphan containment, or hard OS-join deadline is claimed. A joined filesystem lookup/process can delay shutdown indefinitely.

## Non-goals

No exactly-once effects, Retry-as-rollback, automatic startup replay, model-authored proof, guaranteed process-tree termination, durable full shell logs, operator evidence-reconciliation command, automatic lease expiry/reset, or old-schema conversion.
