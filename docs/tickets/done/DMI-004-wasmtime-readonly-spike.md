**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-004 — Early read-only Wasmtime component spike

- **Phase / priority:** 1 MVP gate / P0 before unsafe tools
- **Status:** Done — isolated read-only proof, 9 passing tests; [evidence and production gaps](../../research/wasmtime-spike.md)
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md)
- **Design:** [ADR-0003](../../decisions/0003-wasm-capability-boundary.md), [Security](../../SECURITY.md)

## Deliver

A time-boxed experiment using the pinned candidate Wasmtime version and a minimal versioned WIT tool world. Guest reads only host-provided fixture data. Give it no ambient filesystem, network, process or credentials. Exercise async/cancellation behavior and limits against current APIs. This is a spike, not production plugin infrastructure.

## Acceptance

- Component loads through typed WIT; unsupported ABI/import is rejected with an actionable diagnostic.
- Guest can read only an explicitly mediated fixture; attempted undeclared filesystem/network/process access fails.
- Document tested Wasmtime version/API, memory/resource limits, guest deadline, cancellation behavior and non-cooperative guest case.
- Cancellation/timeout does not claim rollback of a host call. Any API gap or unsafe limitation blocks enabling unsafe tools and is recorded for ADR-0003.
- Publish a clear go/no-go and next implementation boundary; do not add a broad host API during the spike.

## How to test

Automated positive fixture plus negative undeclared-import, oversized-memory, timeout, cancellation and malformed-component cases. Run on the project's supported target; record reproducible commands and observations. Required before [DMI-010](DMI-010-approved-write-and-process-tools.md).
