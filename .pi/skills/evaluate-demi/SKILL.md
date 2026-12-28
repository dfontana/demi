---
name: evaluate-demi
description: Judge Demi workflow evidence against the owner's intent and UX guidance, fix and recheck findings, and prepare a review artifact for annotation. Use after experience-demi or when reviewing a user-facing change.
---

# Evaluate Demi

Read the request, [UX guidance](../../../docs/UX.md) and the evidence from
[experience-demi](../experience-demi/SKILL.md). Start from what the owner can
see and do. Use implementation details to investigate a finding afterward.
For an internal critique, report findings inline without editing or publishing.
Stage privately. Finish the investigation, internal reviews, checks and
edits before publishing one finished owner-facing artifact per round.
Do not wait for approval or republish to add progress.

## Decide what needs another pass

1. Walk the captured states in order. Can the owner identify the target,
   predict the next key, see the result and get back without losing work?
   Check affected widths for clipping, confusing focus and unreachable text.
2. For each problem give the state, action, observed result and owner impact.
   For example, “After acknowledging Comet at 54×28 the count drops, but the
   selected name is clipped. I can't tell which project a second press affects.”
   This is an example finding, not a known bug.
3. Fix reproducible in-scope problems and repeat the affected journey on the
   new revision. Replace stale evidence. Stop when the intended outcome is
   observed and no known in-scope problem remains, or surface the specific
   blocker or design choice. Separate missing evidence from a passing result.
   Keep the independent review and validation in [AGENTS.md](../../../AGENTS.md).

## Give the owner one review

Make a short static Markdown or HTML entry with a clear heading for each
decision or state, so the owner can annotate it directly. Include:

- The goal, candidate revision and one sentence on what changed.
- Matched before/after excerpts with keys, dimensions and observable effects.
  Label missing baselines, simulations and any limits on visual verification.
- What was fixed and rerun, remaining gaps, and only decisions needing the
  owner's judgment. Give a recommendation for each open choice.

Follow [Review artifacts](../../../docs/guide.md#review-artifacts).
When available, stage only reviewed, sanitized files under
`$DEMI_ARTIFACT_STAGE/<key>/`. For a single Markdown page call
`artifact_publish({key, title, entry: "index.md", files: ["index.md"]})`.
Check the receipt before sharing the link. Only a delivered **Request revision** for
this edition (browser or Artifacts `r`) permits the same creator to replace
it. Finish and check those edits before publishing once at the same key.
Include both sides of a comparison; never use a different key to bypass a freeze.

If hosting or the tool is unavailable, give the review inline and state the
limitation. Do not change daemon settings. Apply feedback the owner sends,
update reusable guidance per AGENTS.md, and recheck affected states. A review
comment alone never authorizes landing or publishing code.
