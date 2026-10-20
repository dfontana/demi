**Archive note:** Done for the bounded host-owned native role/policy core described below. DMI-035/036 file/shell adapter acceptance and DMI-015 integrated workflow acceptance remain separate; DMI-035/036 are now Done within bounded contracts, while the integrated workflow remains open. This record does not claim macOS parity, sandboxing, or authenticated same-user authorization.

# DMI-031 — Native tool trust policy

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Done — accepted bounded host-owned native role/policy core; this does not accept the separate file/shell adapter tickets or integrated DMI-015 workflow
- **Depends on:** [DMI-007](DMI-007-effect-ledger-crash-matrix.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md)
- **Design:** [ADR-0002](../../decisions/0002-durability-and-effects.md), [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../../ARCHITECTURE.md), [Security](../../SECURITY.md)

## Deliver

Implement the host-owned trust/role policy for the target native coding workflow. A normal coding task may use native file and Unix-shell tools under the launching OS user's ordinary authority without per-operation approval or per-agent workspace registration/grants. A worker inherits that task authority; an agent cannot authorize its own limit expansion. Keep the emissary/coordinator role genuinely read-only, including jj: it may inspect files and task status but does not receive file-mutation, shell, or VCS-mutation tools. DMI-032's explicit user toggle may switch the foreground task into a worker role; that does not grant tools to the coordinator role. Advisors retain ordinary tools and are only instructed to be read-only; this is not enforced isolation.

The replacement may break existing Read/Write/Process CLI, API, configuration, and database behavior; do not build compatibility shims or a migration path. Older unsupported database/config formats may require new disposable state, but never automatically delete user files/databases or reinterpret old approvals/grants as new authorization. If legacy records are present, they do not authorize the new native policy. Preserve host-owned task identity, role checks, durable intent/outcome recording, provenance, and run/generation fencing.

State plainly that cwd, a jj workspace, model instructions, filtering, and ordinary OS-user access are not confinement. Native commands and their children can reach files, credentials, network, and local services permitted to the launching user. Do not broaden authority for Wasmtime guests, packages, MCP/remote callers, or Store/RPC interfaces.

## Accepted bounded implementation — 2026-10-19

The host-owned native role/policy core is accepted within this ticket's contract. It keeps role/task authority in the host, preserves ambient OS-user authority for ordinary native work, and does not turn the emissary palette or advisor instructions into a sandbox. Eight regression cases cover shutdown/stop and failed-DB fencing, joined-worker capacity holds and outcome fallback, reconcile-before-join ordering, and advisor capacity-limit accounting.

Fresh independent Sol core review against planning checkpoint `e7c19306` returned **CLEAN in round 2**: two completed reviews with one core fix round. Parent validation at first-wave checkpoint `949dfedd0c6cec181fc5ccda15f11177839f73f2` (`vwouxxmz`) passed Rust 1.96.1 formatting, strict workspace Clippy, **606 workspace tests passed / 17 ignored**, workspace build, and Unix PTY smoke; Rust 1.89.0 `demi-core` passed **254 tests**. Results: `/tmp/demi-redesign-validation-new/results.json`.

This acceptance is for DMI-031's core trust/role policy. It does not itself accept DMI-035/036's native file/shell adapters (accepted separately within bounded scopes) or the integrated DMI-015 workflow. Validation was on Linux; no macOS execution or parity claim is made. No live provider, credential inspection, external-network test, or real user data was used. Native execution remains ordinary OS-user authority, not confinement or an authenticated same-user ACL.

## Acceptance

- New native-tool admission checks the host-owned agent role/task context; workers receive the task's native authority without per-agent grant setup, while emissary-only actions cannot mutate files, run commands, or mutate jj state.
- Models cannot change session worker/fan-out limits or turn an advisor's instruction-only read-only role into an enforced capability claim.
- Native effects preserve durable intent, observed outcome, provenance, and stale-result fencing across same-version restart/reopen; no transaction spans a tool, provider, or user wait and no ambiguous effect is replayed automatically.
- The target policy does not depend on old grant/approval state, and no old CLI/API/database compatibility or schema-conversion gate is required. Unsupported old formats may be rejected with guidance to use new disposable state; never auto-delete existing files/databases or treat old approvals/grants as authority. Same-version restart/reopen preserves intent, observed outcomes, provenance, uncertainty, and fences; ambiguous effects are never blindly replayed.
- User-facing documentation describes ambient OS-user authority and explicitly makes no sandbox, cwd-confinement, same-root ACL, or credential-secrecy claim.
- Linux and macOS behavior is either implemented or fails closed with a specific documented limitation; no Windows path is added.

## How to test

Use disposable Stores and directories. Test worker/emissary/advisor role routing, inherited task authority, OS permission failures, and same-version result fencing across cancellation/restart/reopen. Do not require old-schema conversion or migration fixtures. Automated tests require no credentials, network, or real workspace.

## Non-goals

This ticket does not implement the file or shell tools (DMI-035/036), worker orchestration (DMI-032), a sandbox, monetary budget, authenticated same-user ACL, or guest/RPC authority. It does not require old behavior preservation or migration; do not silently treat legacy approvals/grants as authority under the replacement policy.
