# DMI-013 — On-demand skill and prompt resources

- **Phase / priority:** 1 MVP / P1
- **Status:** Partial — native API candidate implemented; parent validation/review and explicit provider-context consumer remain
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Read native skill directories and Markdown prompt templates as resources, separate from executable tools/components. Advertise skill name/description first; load instructions and referenced files only when selected. Keep source provenance and trust visible.

## Candidate implementation

`demi-resources` provides explicitly configured absolute source roots, typed skill/prompt resources, disabled/untrusted-source filtering, deterministic project-over-global precedence, bounded YAML-frontmatter discovery, lazy selected-content/reference reads through `demi_workspace::Workspace`, provenance and an untrusted marker on all returned text, safe diagnostics, explicit reload generations, and typed literal template interpolation. No host/provider automatically loads selected text into model context, and nothing is discovered from ambient user/project paths. The exact contract, dependency rationale, snapshot limitations and Linux evidence are in [native resource research](../research/native-resources.md).

Round-1 worker fixes address all four supplied review findings: shared built-in protected-path policy for discovery/selection/references, complete bounded YAML validation including ignored fields and alias complexity, a separate 64 KiB prompt-body bound, and actual-EOF-aware closing fences. Worker observed eight failing pre-fix regressions, then **389 workspace / 162 core MSRV tests** passing (baseline **376 workspace**), fmt/strict Clippy/build/PTY, and **20 repeated runs each** of the 25-test resource, 25-test workspace-library and 6-test ReadOnly suites. Evidence and parser-backend rationale are in the [round-1 worker record](../research/native-resources.md#round-1-review-fixes--worker-evidence-pending-fresh-review). **Pending fresh parent/independent review; not accepted.**

This is a native library increment, not full DMI-013 completion or parent acceptance. Same-user callers choose roots/trust and can choose when/where to pass selected text; source content does not have immutable filesystem snapshot/content-hash pinning; macOS confinement remains fail-closed. DMI-015 or another explicit host integration must prove no resource enters provider context unless explicitly selected by policy.

## Acceptance

- Skills, prompt templates, tools and executable components have distinct types/lifecycles.
- Referenced skill files resolve beneath the declared root and obey workspace/resource policy; source reload is explicit.
- Skill text and referenced content are marked untrusted; no automatic grants or hidden context injection.
- Disabled/untrusted project source can be excluded without breaking other skill sources; bad files produce actionable diagnostics.
- Provider context receives no resource unless a host explicitly selects it under policy and preserves provenance/untrusted markers.

## How to test

Fixture tests for global/project precedence, discovery versus lazy loading, relative resource lookup, traversal/symlink escape, disable/reload, malformed frontmatter/template interpolation and prompt-injection text. Verify no skill is loaded into a provider context unless selected by policy.
