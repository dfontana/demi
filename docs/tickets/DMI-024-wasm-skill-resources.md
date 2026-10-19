# DMI-024 — Wasm skill and resource provider

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-021](DMI-021-host-neutral-ui-contract.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [DMI-013](done/DMI-013-on-demand-skills.md), [DMI-040](done/DMI-040-lazy-skills-and-prompts.md)

## Deliver

Allow a Wasm component to provide discoverable skill/prompt/resource metadata separately from tool execution. Host resolves guest resource references under explicit guest-granted roots, records provider identity/version and loads instruction text only on request. This is distinct from DMI-040's automatic native discovery of text-only user/project skills and prompts: native discovery does not grant a component root, execute code, or bypass guest grants. Imported instructions remain untrusted.

## Acceptance

- Host can enumerate bounded metadata without loading full skill bodies; selected content and supporting files resolve only inside granted resource root.
- Disable/reload/revoke updates discovery atomically; in-flight context pins source/version and stale handles fail closed.
- Skills, prompt templates, tools and executable extensions remain distinct; no implicit capability expansion or hidden secret injection.
- Native file-based source is retained as fallback.

## How to test

Component fixtures for discovery, lazy load, related-file lookup, disabled/untrusted source, hash update, traversal/symlink escape, malformed metadata and reload while a skill is in use. Verify resource provenance appears in context diagnostics.
