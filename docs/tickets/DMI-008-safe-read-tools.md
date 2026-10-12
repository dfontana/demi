# DMI-008 — Audited read-only coding tools

- **Phase / priority:** 1 MVP / P0
- **Status:** In progress — confined read/list/literal-search primitives tested; per-agent workspace grants and durable runtime dispatch still required. [Current evidence and remaining work](../research/read-tools.md)
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-007](DMI-007-effect-ledger-crash-matrix.md), [DMI-009](DMI-009-workspace-path-confinement.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md)
- **Design:** [Security](../SECURITY.md), [DMI-004](DMI-004-wasmtime-readonly-spike.md)

## Deliver

Add a small useful native read-only set (list files, read bounded file, search workspace; optionally inspect Git status) through the shared tool invocation and permission pipeline. Host policy, not tool annotations/model claims, marks effects read-only. No write, shell or network capability here.

## Acceptance

- Validate schema/arguments and root capability for every call, including nested/model calls.
- Results have stable invocation IDs, bounded bytes/count/depth and structured errors; secrets and ignored/protected paths follow policy.
- A child without workspace grant cannot invoke the tool; a model cannot elevate scope by changing arguments or tool metadata.
- Read result is auditable and not automatically treated as trusted instructions. Tool failures do not kill the supervisor.

## How to test

Temp workspace tests for allowed reads, denied outside-root/secret paths, invalid schema, output limits, cancellation and nested invocation. Verify no file metadata/content outside grant is returned; fuzz path/query arguments where practical.
