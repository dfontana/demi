# DMI-029 — Extension parity and cross-boundary security suite

- **Phase / priority:** 3 Extensibility exit gate / P0
- **Status:** Planned
- **Depends on:** [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-020](DMI-020-wasm-provider-world.md), [DMI-021](DMI-021-host-neutral-ui-contract.md), [DMI-022](DMI-022-wasm-input-adapter.md), [DMI-023](DMI-023-wasm-renderer.md), [DMI-024](DMI-024-wasm-skill-resources.md), [DMI-025](DMI-025-todo-capability.md), [DMI-026](DMI-026-helix-editor.md), [DMI-027](DMI-027-mcp-capability.md), [DMI-028](DMI-028-marketplace-packages-trust.md)
- **Design:** [Security](../SECURITY.md), [extension requirements](../research/extension-requirements.md)

## Deliver

A shared acceptance suite proving tool/provider/input/render/skill behavior stays usable across Ratatui and the alternative frontend, with extension reload, crashes, permission revocation and native/plain fallback. Prove a Wasm semantic-view component can replace the whole application presentation/action flow; tool-row rendering, themes, and richer prompts alone do not count. Close parity gaps as small follow-up tickets; do not reimplement private framework internals.

## Acceptance

- Each required capability works through both frontends or returns a defined unsupported result; no guest terminal output or frontend-specific types cross WIT.
- Full-view fixture replaces native presentation for agent navigation, transcript/mail, progress/status, errors, dialogs/approval and actions under both frontends; host retains platform input/paint duties and safe fallback.
- Tool rendering is separate from execution and supports restored/unregistered calls; input/editor disable restores prior behavior.
- Incompatible ABI/import, stale generation/handle, capability escalation, secret exfiltration, path escape, prompt-injected approval bypass and resource exhaustion are rejected.
- Reload does not duplicate registrations or strand explicitly durable agents; grants are reevaluated when identity/digest changes.
- Research acceptance scenarios in `extension-requirements.md` are mapped to automated tests or documented exclusions.

## How to test

Run integration/fuzz suites with malicious guest fixtures and fake MCP/package/provider servers under both frontends. Exercise the complete app-view workflow, SDK conformance examples from DMI-019, restart, revocation, context provenance and output limits. Require sanitized test evidence and record any unsupported feature explicitly.
