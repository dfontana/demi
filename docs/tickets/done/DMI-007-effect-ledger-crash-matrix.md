**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-007 — Invocation ledger and ambiguous-effect crash matrix

- **Phase / priority:** 1 MVP safety gate / P0 before effectful tools
- **Status:** Done — schema v2, runtime integration, operator CLI and crash matrix validated; [evidence/limits](../../research/effect-ledger.md)
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md)
- **Design:** [ADR-0002](../../decisions/0002-durability-and-effects.md), [Security](../../SECURITY.md)

## Deliver

Persist stable external invocation IDs, run/generation, effect class, intent/start/outcome and retry/reconciliation policy. Recovery classifies ambiguous starts instead of blindly repeating them. Keep calls outside transactions and expose unresolved outcomes to the operator.

## Acceptance

- Crash before intent permits no effect; after intent/before start is safe to reconcile; during and after effect/before outcome becomes `unknown` unless proved retry-safe.
- Read-only, idempotent-with-recipient-key, reconcilable and unsafe classes each have explicit recovery behavior.
- Unsafe/unknown outcome is not automatically replayed; model retry is explicit and discloses duplicate-cost risk.
- Cancel/effect completion races are fenced; durable state says what is known without claiming rollback or exactly once.

## How to test

Inject deterministic failpoints before intent, after intent, during mocked effect, and after effect/before result commit; restart at each point and assert state and number of external invocations. Include cancellation racing with a late success and reconciliation success/failure.
