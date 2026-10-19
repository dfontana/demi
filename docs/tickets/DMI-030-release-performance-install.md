# DMI-030 — Release packaging and performance/install gate

- **Phase / priority:** 3 Extensibility exit gate / P1
- **Status:** Planned
- **Depends on:** [DMI-018](DMI-018-runtime-install-performance-baseline.md), [DMI-028](DMI-028-marketplace-packages-trust.md), [DMI-029](DMI-029-extension-parity-security-suite.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [ADR-0004](../decisions/0004-dependency-reuse-and-rig-gate.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md)

## Deliver

Turn measured baselines into declared supported workload/resource budgets, produce reproducible install/update/uninstall packages, and verify DB/plugin migration, backup/restore and rollback. Resource measurements must reflect ADR-0005's explicit shell contract: omitted deadline means no deadline, full ephemeral output has no harness size cap, and users may supply external OS quotas. Worker/fan-out limits are not guaranteed monetary budgets. Include Wasmtime/compiler, component-cache and native fallback behavior in packaging plan. Review Rust dependencies against ADR-0004 and record a version/license/security/maintenance inventory; guest example toolchains remain explicit developer prerequisites, not promised runtime language support.

## Acceptance

- Linux/macOS target architectures and install/update/remove paths are explicit; Windows and other host OSes are out of scope. User data is backed up and never silently deleted.
- Clean install and upgrade tests preserve agent state; component ABI/package update failure rolls back registrations and reports actionable error.
- Measured startup, DB/search/replay, native and semantic-view rendering latency/overhead, foreground responsiveness during delegated work, configured worker concurrency, guest CPU/memory, ephemeral shell-output disk use, and install footprint are reported with environment/workload; only measured values are claimed. Proposed limits are set only after comparing a reproducible workload with DMI-018 baselines. No guaranteed dollar cap, harness output-size cap, or default shell deadline is claimed.
- Direct and material transitive Rust dependencies have documented rationale, license, MSRV/platform and maintenance/security posture under ADR-0004; no unreviewed framework/orchestrator enters kernel contracts.
- Agreed limits have deterministic failure behavior and leave the root/control path responsive.
- Final release checklist includes DMI-029 security/parity suite and SQLite restore/integrity checks.

## How to test

Reproducible CI install/upgrade/rollback jobs where supported, populated DB backup/restore, deliberately incompatible/corrupt component update, bounded guest-resource fixtures, and repeatable native/full-view workload measurements against recorded baselines. Measure/report shell disk-growth exposure without creating a false harness cap. Validate the Rust dependency inventory/policy and document unsupported targets and recovery commands.
