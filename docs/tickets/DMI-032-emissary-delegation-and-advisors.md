# DMI-032 — Foreground emissary, delegation, advisors, and worker limits

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Planned
- **Depends on:** [DMI-011](done/DMI-011-bounded-scheduler-mail-acl.md), [DMI-031](DMI-031-native-tool-trust-policy.md), [DMI-033](DMI-033-model-pool-and-session-defaults.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Make the foreground emissary an available conversation while substantive work runs in durable in-process workers. Provide a generic agent-facing delegation/task interface; the emissary chooses whether to reuse a worker, create one, or fan out. A foreground turn must not await an entire worker task before it can accept/respond to user input. Preserve one serialized turn per agent and ordered, provenance-bearing child mail/results. The TUI's viewed agent is the input target; make it obvious and make returning to the emissary easy.

Delegation is the default. The emissary/coordinator role is genuinely read-only, including for jj: it has no direct mutation, shell, or VCS-mutation tools. A TUI slash action toggles direct-work mode for the current app session; this explicitly changes the foreground task's role from emissary to a direct worker, which may work itself and still delegate. The coordinator role itself never gains write tools. The toggle affects only subsequent work, does not cancel/transfer/re-model existing workers, and resets to delegation on reopen. Choose and document the command name during implementation.

Any agent may request an advisor for questions, research, or additional reasoning. Advisors can use all ordinary work tools, may select/escalate to other eligible pool models without a per-escalation prompt, and receive a read-only instruction only. Clearly state that this is not read-only capability isolation or a hard cost ceiling. Ordinary automatic routes use the configured default or cheap preset; explicit user choice and advisor routing may use another eligible pool model.

Configure maximum concurrent workers and maximum fan-out. Advisors count as workers. Preserve foreground capacity; queued/waiting agents should not hold an active worker slot. Choose and document concrete defaults, counting rules, and a finite upper bound for user-approved session increases. If a requested operation exceeds a limit, show the requested capacity and ask the user to permit or deny a finite increase for this app session only; there is no remove-all-limits option. The model cannot grant it. Denial gives the agent enough capacity information to reduce or serialize work. Coalesce equivalent outstanding requests and prevent approval loops. Session close/reopen resets any temporary increase. These are concurrency limits, not dollar caps.

## Acceptance

- A delayed child does not park the foreground conversation; user messages can be received while child work continues, with no promise of concurrent turns within one agent.
- Worker identity, task assignment, model, input target, result provenance and ordering survive restart; late results are fenced and an old worker is not silently retargeted by direct-mode toggles or branch changes.
- Emissary role boundaries and worker authority match DMI-031. Direct mode applies only to subsequent work in the current session.
- Advisor calls are available to any agent, use eligible pool models, count against worker/fan-out limits, and are presented as instruction-only read-only (never as an enforced sandbox).
- Limit overflow shows the requested capacity and has a concrete user permit/deny flow; documented defaults/counting rules and a finite override ceiling are enforced. An allowed increase is session-scoped, denial is recoverable, and reopen restores configured limits. Waiting agents do not unnecessarily consume running capacity.
- No product path describes concurrency/fan-out controls as a dollar budget or spawns agent subprocesses.

## How to test

Deterministic provider fixtures and a disposable DB test parent availability during slow children, input target selection, worker reuse/fan-out, advisors and escalation, worker-slot release while waiting, saturation, equivalent request coalescing, permit/deny, session reset, restart ordering, and generation fencing. No live provider or credential is required.

## Non-goals

No daemon/background execution after app exit, multi-turn concurrency within one agent, automatic model-authorized quota growth, enforced advisor isolation, guaranteed monetary limit, or general workflow framework.
