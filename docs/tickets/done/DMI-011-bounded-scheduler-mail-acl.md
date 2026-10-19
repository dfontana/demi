**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-011 — Bounded scheduler, model delegation, and mailbox authorization

- **Phase / priority:** 1 MVP / P0
- **Status:** Done — schema-4 host-authorized control operations, exact task/attempt awaits, finite quotas and typed delegation-first submissions; [evidence/limits](../../research/authorized-delegation.md). Native Store remains trusted-local, not authenticated RPC.
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md)
- **Design:** [Architecture](../../ARCHITECTURE.md), [Security](../../SECURITY.md)

## Deliver

Add an authenticated caller context and host-owned model operations `spawn_agent`, `await_agent`, `message_agent`, and `request_input`. The current foundation has no caller principal or ACL; its same-root source check is only a routing constraint. The MVP kernel distinguishes the local owner from model/agent callers, authorizes every command by host-derived identity and scoped grant, and never trusts a supplied agent ID as authority.

Make scheduler admission, per-agent serialization, global/per-parent concurrency, queue depth, recursion, and root-turn capacity explicit. Give the user-facing root a delegation-first policy for suitable coding work: start with one bounded delegated subtask before local implementation. The user may explicitly request bounded sibling fan-out; model-driven fan-out is quota-limited, and child recursion is denied unless separately granted. A parent may await a child without holding a worker or DB transaction. Preserve responsive user navigation/control and independent siblings.

## Acceptance

- Caller identity is attached by the host, not supplied as an unchecked payload field. Owner and agent commands have distinct scopes; child agents cannot message arbitrary siblings/roots, gain parent grants, or create descendants without an explicit grant.
- All limits are finite/configurable and enforced atomically: one active run per agent, global and per-parent concurrency, bounded queue/agent count/depth, and no child saturation of the separate root-turn slot. Document that this does not guarantee multiple root turns concurrently.
- `spawn_agent` returns a durable child identity/receipt; `message_agent` enforces parent/child or explicitly granted routes and committed mail order; `request_input` durably pauses the requesting run until owner input resumes it.
- `await_agent` durably parks the parent without occupying a worker. If the awaited child completes, the result is delivered to the parent exactly once and the parent is automatically made runnable once. Duplicate completion/event delivery cannot duplicate the wake. A child notification without an active await is visible but does not trigger a turn; parent/child completion cannot create echo loops.
- Root delegation-first behavior is part of the MVP root policy and has a deterministic test proving that a suitable coding request initiates a bounded delegation before local implementation. Additional sibling fan-out requires an explicit user request and remains subject to quotas; recursive agent fan-out is denied by default.
- User can inspect, steer and cancel any authorized agent while others run; subtree cancellation policy is explicit and consistent. Admission, rejection and authorization decisions are auditable without secret contents.

## How to test

Use deterministic model/tool fixtures and delayed children. Test forged caller/target IDs, cross-root/sibling denials, explicit grants, owner-requested fan-out at/over limits, recursion denial, per-agent serialization, queue saturation, independent siblings, and root/control progress. Test child completion both before and after `await_agent`, restart with a parked parent, duplicate completion delivery, repeated await/message IDs, one automatic parent receive/wakeup, and absence of wake/echo loops for ordinary notifications. Test `request_input` pauses until user reply, plus subtree cancellation and ordered steer/send delivery across restart. No live provider is required in CI.
