# DMI-013 — On-demand skill and prompt resources

- **Phase / priority:** 1 MVP / P1
- **Status:** Planned
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Read native skill directories and Markdown prompt templates as resources, separate from executable tools/components. Advertise skill name/description first; load instructions and referenced files only when selected. Keep source provenance and trust visible.

## Acceptance

- Skills, prompt templates, tools and executable components have distinct types/lifecycles.
- Referenced skill files resolve beneath the declared root and obey workspace/resource policy; source reload is explicit.
- Skill text and referenced content are marked untrusted; no automatic grants or hidden context injection.
- Disabled/untrusted project source can be excluded without breaking other skill sources; bad files produce actionable diagnostics.

## How to test

Fixture tests for global/project precedence, discovery versus lazy loading, relative resource lookup, traversal/symlink escape, disable/reload, malformed frontmatter/template interpolation and prompt-injection text. Verify no skill is loaded into a provider context unless selected by policy.
