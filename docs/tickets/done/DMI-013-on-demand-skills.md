**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-013 — On-demand skill and prompt resources

- **Phase / priority:** 1 MVP / P1
- **Status:** Done — accepted bounded native resource discovery/selection API; provider-context consumer remains separate
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md)
- **Design:** [Architecture](../../ARCHITECTURE.md), [extension requirements](../../research/extension-requirements.md)

## Deliver

Read native skill directories and Markdown prompt templates as resources, separate from executable tools/components. Advertise skill name/description first; load instructions and referenced files only when selected. Keep source provenance and trust visible.

## Implemented native API

`demi-resources` provides explicitly configured absolute source roots, typed skill/prompt resources, disabled/untrusted-source filtering, deterministic project-over-global precedence, bounded YAML-frontmatter discovery, lazy selected-content/reference reads through `demi_workspace::Workspace`, provenance and an untrusted marker on all returned text, safe diagnostics, explicit reload generations, and typed literal template interpolation. No host/provider automatically loads selected text into model context, and nothing is discovered from ambient user/project paths. The exact contract, dependency rationale, snapshot limitations and Linux evidence are in [native resource research](../../research/native-resources.md).

Round-1 worker fixes address all four supplied review findings: shared built-in protected-path policy for discovery/selection/references, complete bounded YAML validation including ignored fields and alias complexity, a separate 64 KiB prompt-body bound, and actual-EOF-aware closing fences. Worker observed eight failing pre-fix regressions, then **389 workspace / 162 core MSRV tests** passing (baseline **376 workspace**), fmt/strict Clippy/build/PTY, and **20 repeated runs each** of the 25-test resource, 25-test workspace-library and 6-test ReadOnly suites. Evidence and parser-backend rationale are in the [round-1 worker record](../../research/native-resources.md#round-1-review-fixes--worker-evidence-pending-fresh-review). This round-1 fix evidence preceded the candidate's fresh independent Sol xhigh CLEAN review in round 2 after one fix round. The later merged DMI-012/013/014 integration received exact Sol xhigh CLEAN in round 1 with zero integration fixes.

This completes DMI-013's bounded native API deliverable, not provider-context integration or the full MVP. Same-user callers choose roots/trust and can choose when/where to pass selected text; source content does not have immutable filesystem snapshot/content-hash pinning; macOS confinement remains fail-closed. Any future provider consumer must prove that resources enter context only after explicit policy selection and preserve provenance/untrusted markers.

## Accepted integrated checkpoint

Fresh independent Sol xhigh review of the merged DMI-012/013/014 integration (`uqtozrup`, against `ff0eefbe`) returned exact CLEAN in round 1 with zero integration fixes. Parent-observed Linux validation passes Rust 1.96.1 fmt, strict workspace Clippy, **425 locked workspace tests**, build and Unix PTY; Rust 1.89.0 `demi-core` tests pass (**189**). Parent also passed 20 default-parallel repetitions each of five focused binaries (100 suite runs / 1,280 checks); worker-reported repetitions across 12 suites (**2,660 checks**) are separate evidence. No integration failures were observed. This crate remains native API only: no automatic provider-context consumer, no ambient discovery and no macOS confinement claim.

## Acceptance

- Skills, prompt templates, tools and executable components have distinct types/lifecycles.
- Referenced skill files resolve beneath the declared root and obey workspace/resource policy; source reload is explicit.
- Skill text and referenced content are marked untrusted; no automatic grants or hidden context injection.
- Disabled/untrusted project source can be excluded without breaking other skill sources; bad files produce actionable diagnostics.
- Provider context receives no resource unless a host explicitly selects it under policy and preserves provenance/untrusted markers.

## How to test

Fixture tests for global/project precedence, discovery versus lazy loading, relative resource lookup, traversal/symlink escape, disable/reload, malformed frontmatter/template interpolation and prompt-injection text. Verify no skill is loaded into a provider context unless selected by policy.
