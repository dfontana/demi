# DMI-024 — Wasm skill and resource provider

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-021](DMI-021-host-neutral-ui-contract.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [DMI-013](DMI-013-on-demand-skills.md)

## Deliver

Allow a component to provide discoverable skill/prompt/resource metadata separately from tool execution. Host resolves resource references under granted roots, records provider identity/version and loads instruction text only on request. Imported instructions remain untrusted.

## Acceptance

- Host can enumerate bounded metadata without loading full skill bodies; selected content and supporting files resolve only inside granted resource root.
- Disable/reload/revoke updates discovery atomically; in-flight context pins source/version and stale handles fail closed.
- Skills, prompt templates, tools and executable extensions remain distinct; no implicit capability expansion or hidden secret injection.
- Native file-based source is retained as fallback.

## How to test

Component fixtures for discovery, lazy load, related-file lookup, disabled/untrusted source, hash update, traversal/symlink escape, malformed metadata and reload while a skill is in use. Verify resource provenance appears in context diagnostics.
