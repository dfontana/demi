# DMI-029 — Extension parity and cross-boundary security suite

- **Phase / priority:** 3 Extensibility exit gate / P0
- **Status:** Planned
- **Depends on:** [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-020](DMI-020-wasm-provider-world.md), [DMI-021](DMI-021-host-neutral-ui-contract.md), [DMI-022](DMI-022-wasm-input-adapter.md), [DMI-023](DMI-023-wasm-renderer.md), [DMI-024](DMI-024-wasm-skill-resources.md), [DMI-025](DMI-025-todo-capability.md), [DMI-026](DMI-026-helix-editor.md), [DMI-027](DMI-027-mcp-capability.md), [DMI-028](DMI-028-marketplace-packages-trust.md), [DMI-031](done/DMI-031-native-tool-trust-policy.md), [DMI-032](done/DMI-032-emissary-delegation-and-advisors.md), [DMI-035](done/DMI-035-native-file-tools.md), [DMI-036](done/DMI-036-unix-shell-and-output-artifacts.md), [DMI-039](done/DMI-039-interruption-recovery-ui.md), [DMI-040](done/DMI-040-lazy-skills-and-prompts.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Security](../SECURITY.md), [extension requirements](../research/extension-requirements.md)

## Deliver

A shared acceptance suite proving tool/provider/input/render/skill behavior stays usable across Ratatui and the alternative frontend, with extension reload, crashes, permission revocation and native/plain fallback. Prove a Wasm semantic-view component can replace the whole application presentation/action flow; tool-row rendering, themes, and richer prompts alone do not count. Close parity gaps as small follow-up tickets; do not reimplement private framework internals.

## Acceptance

- Each required capability works through both frontends or returns a defined unsupported result; no guest terminal output or frontend-specific types cross WIT.
- Full-view fixture replaces native presentation for agent navigation, transcript/mail, progress/status, errors, applicable user-choice dialogs (such as worker-limit/recovery), and actions under both frontends; host retains platform input/paint duties and safe fallback. Ordinary native file/shell actions do not require per-operation approval dialogs.
- Tool rendering is separate from execution and supports restored/unregistered calls; input/editor disable restores prior behavior.
- Incompatible ABI/import, stale generation/handle, guest capability escalation, secret exfiltration, path escape, prompt-injected authority/limit escalation, and guest resource exhaustion are rejected.
- Tests distinguish trusted native OS-user authority from explicit Wasm/MCP/RPC grants; the native working directory is not treated as confinement. Advisor read-only behavior is instruction-only, not an isolation guarantee, and concurrency limits are not dollar caps.
- Shell tests document the accepted no-default-deadline and uncapped ephemeral-log behavior rather than claiming a harness resource cap.
- Reload does not duplicate registrations or strand explicitly durable agents; grants are reevaluated when identity/digest changes.
- Research acceptance scenarios in `extension-requirements.md` are mapped to automated tests or documented exclusions.

## How to test

Run integration/fuzz suites with malicious guest fixtures and fake MCP/package/provider servers under both frontends. Exercise the complete app-view workflow, SDK conformance examples from DMI-019, restart, revocation, context provenance and output limits. Include native role/authority boundary fixtures, advisor labeling, and accurate shell risk reporting. Require sanitized test evidence and record any unsupported feature explicitly.
