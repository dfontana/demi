# DMI-031 — Native tool trust policy and transition boundary

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** Planned
- **Depends on:** [DMI-007](done/DMI-007-effect-ledger-crash-matrix.md), [DMI-011](done/DMI-011-bounded-scheduler-mail-acl.md)
- **Design:** [ADR-0002](../decisions/0002-durability-and-effects.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Implement the host-owned trust/role policy for the target native coding workflow. A normal coding task may use native file and Unix-shell tools under the launching OS user's ordinary authority without per-operation approval or per-agent workspace registration/grants. A worker inherits that task authority; an agent cannot authorize its own limit expansion. Keep the emissary/coordinator role genuinely read-only, including jj: it may inspect files and task status but does not receive file-mutation, shell, or VCS-mutation tools. DMI-032's explicit user toggle may switch the foreground task into a worker role; that does not grant tools to the coordinator role. Advisors retain ordinary tools and are only instructed to be read-only; this is not enforced isolation.

The current implementation paths remain unchanged until their replacements are usable. Add the new policy boundary without silently changing existing Read/Write/Process grants, approval routes, registrations, or pending database records. Define a deliberate later transition/migration: legacy pending approvals and interrupted effects remain inert and must never execute merely because the new policy is selected. Preserve host-owned task identity, role checks, durable intent/outcome recording, provenance, and run/generation fencing.

State plainly that cwd, a jj workspace, model instructions, filtering, and ordinary OS-user access are not confinement. Native commands and their children can reach files, credentials, network, and local services permitted to the launching user. Do not broaden authority for Wasmtime guests, packages, MCP/remote callers, or Store/RPC interfaces.

## Acceptance

- New native-tool admission checks the host-owned agent role/task context; workers receive the task's native authority without per-agent grant setup, while emissary-only actions cannot mutate files, run commands, or mutate jj state.
- Models cannot change session worker/fan-out limits or turn an advisor's instruction-only read-only role into an enforced capability claim.
- Native effects preserve durable intent, observed outcome, provenance, and stale-result fencing; no transaction spans a tool, provider, or user wait and no ambiguous effect is replayed automatically.
- Existing legacy APIs and product routes retain their current behavior until a replacement is usable. Migration/reopen fixtures prove saved grants and approvals are not silently promoted, dispatched, or replayed; pending/unknown records remain inspectable and inert.
- User-facing documentation describes ambient OS-user authority and explicitly makes no sandbox, cwd-confinement, same-root ACL, or credential-secrecy claim.
- Linux and macOS behavior is either implemented or fails closed with a specific documented limitation; no Windows path is added.

## How to test

Use disposable Stores and directories. Test worker/emissary/advisor role routing, inherited task authority, OS permission failures, old-schema reopen with pending approvals and interrupted effects, and result fencing across cancellation/restart. Assert no legacy effect executes on migration. Automated tests require no credentials, network, or real workspace.

## Non-goals

This ticket does not implement the file or shell tools (DMI-035/036), worker orchestration (DMI-032), a sandbox, monetary budget, authenticated same-user ACL, or guest/RPC authority. It must not silently rewrite the existing native tool paths before their replacements and migration are ready.
