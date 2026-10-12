# DMI-027 — Permissioned MCP registry and tools

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-010](DMI-010-approved-write-and-process-tools.md), [DMI-019](DMI-019-versioned-wit-tool-host.md)
- **Design:** [Security](../SECURITY.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Add host-owned MCP server metadata and tool invocation for selected transports (stdio and streamable HTTP if supported by the chosen client). Servers default disabled; discovery, invocation, status and reconnect pass through host capability and tool policy. OAuth/credentials stay host-managed. MCP is not a bypass around tool approvals.

## Acceptance

- Configured-but-disabled server is unreachable; enabling/revoking is explicit and invocation re-checks current grant.
- MCP tools are namespaced, schema-validated, bounded and audited; nested/model calls use same ACL/effect/approval pipeline.
- Child gets only explicitly enabled server identities and scoped capabilities, never credential values/config; identity changes invalidate old grants.
- OAuth failures do not loop; user can inspect status and explicitly retry/re-authenticate.
- No secret is persisted in transcript, event, tool result, mailbox, component memory snapshot or logs.

## How to test

Fake MCP servers for disabled/enabled/revoked, malformed schema, nested tool permission, timeout, cancellation, reconnect/auth failure and child handoff. Scan captured DB/log/mail artifacts for seeded fake credentials.
