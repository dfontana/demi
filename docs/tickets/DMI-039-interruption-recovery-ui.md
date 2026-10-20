# DMI-039 — Paused-session interruption and recovery UI

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Planned
- **Depends on:** [DMI-007](done/DMI-007-effect-ledger-crash-matrix.md), [DMI-014](done/DMI-014-client-command-event-api.md), [DMI-031](done/DMI-031-native-tool-trust-policy.md), [DMI-032](done/DMI-032-emissary-delegation-and-advisors.md), [DMI-035](done/DMI-035-native-file-tools.md), [DMI-036](done/DMI-036-unix-shell-and-output-artifacts.md)
- **Design:** [ADR-0002](../decisions/0002-durability-and-effects.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Restore conversation and task state as **paused** on reopen. Do not launch provider requests, commands, or unfinished work merely because an app opened. Replace operator-only recovery/closure rituals with understandable TUI continuation and per-operation recovery choices. Show the affected task, exact operation, what is known/unknown, and any retained evidence.

Offer:

- **Retry:** explicitly create a new linked attempt for the selected operation. Warn that the old effect/provider billing may already have occurred and a process may still be running. Retain the old attempt's uncertainty/evidence; never reset its ledger row or imply non-execution.
- **Stop:** stop further task work and request cancellation of tracked work. Do not claim rollback or guaranteed orphan termination.
- **Let the agent decide:** provide interruption context/evidence and let the model investigate and choose repair under normal task authority. Do not fabricate proof or require separate operator evidence reconciliation.

Bookkeeping repair, missing call/result pairing and late-result fencing remain harness-owned. Keep known observations, ordering, provenance, and durable outcomes. Ephemeral shell artifacts may be missing after restart; their absence does not convert a known exit/cancel/timeout into an uncertain effect.

## Acceptance

- Reopen restores all unfinished sessions paused and does not automatically schedule external work; explicit user continuation is required.
- Uncertain effects identify task and exact operation and offer Retry/Stop/Let the agent decide with clear limitations and retained evidence.
- Retry is a distinct linked attempt; the old unknown attempt remains unchanged and visible. No model-independent retry loop or automatic ambiguous replay exists.
- Stop requests cancellation without claiming rollback/orphan termination. Agent-directed recovery can inspect/change state under DMI-031 ordinary native authority and retains provenance.
- Harness-owned call/result repair preserves ordering and run/generation fences, including late results, missing ephemeral logs, partial observations, and crash/reopen races.
- Same-version reopen/recovery never replays ambiguous work or treats legacy approval records as authority under the replacement policy. No old-schema conversion or CLI/API compatibility gate is required; unsupported older state may require new disposable state, never automatic deletion.

## How to test

Use disposable current-version DBs, deterministic provider/tool fixtures, app-process crash/reopen tests where appropriate, shell artifact deletion, and controlled result races. Cover paused startup, explicit continuation, each recovery choice, linked attempts, stopped work, late results, missing pair repair, known exit with missing artifact, and unchanged old unknown evidence. No old-schema migration/conversion fixture is required. No credentials, network, or actual workspace is used.

## Non-goals

No exactly-once effects, retry-as-rollback, automatic startup replay, model-authored proof, guaranteed process-tree termination, durable full shell logs, or separate public evidence-reconciliation workflow.
