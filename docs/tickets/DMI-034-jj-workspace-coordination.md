# DMI-034 — jj workspace coordination for delegated work

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** In progress
- **Depends on:** [DMI-031](done/DMI-031-native-tool-trust-policy.md), [DMI-032](done/DMI-032-emissary-delegation-and-advisors.md), [DMI-036](done/DMI-036-unix-shell-and-output-artifacts.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md)

## Implementation progress — 2026-10-19

Implementation has started on a bounded execution-directory assignment seam: freeze the assigned execution directory in persisted task/assignment state, bind it to the exact run assignment, and pass that directory as the per-dispatch cwd for native file and shell work. Deterministic tests are part of this slice. The source implementation is being handled separately; this documentation update has no new source-validation evidence and makes no acceptance claim.

The remaining DMI-034 contract is still open: existing-jj prerequisite handling, owned jj workspace creation/assignment/collection/cleanup, coordination of shared repository lifecycle mutations, dirty/unowned-state preservation, and conflict/integration handoff. This is not completion of DMI-034, the MVP, or the backlog. Next action: finish and validate the execution-directory seam, then implement the remaining managed jj coordination and review the integrated result.

## Deliver

Add jj-first workspace coordination for delegated coding tasks. The emissary chooses a shared directory for disjoint work and separate jj workspaces for conflicting/concurrent implementations. Pass each worker its assigned directory explicitly. Delegate jj mutation—including workspace creation, integration, cleanup, and semantic conflict repair—to workers; the emissary has no special coordinator-write exception. Existing jj is required for managed workspace operations. Do not initialize or convert a repository automatically. Basic shared-directory work may remain available without jj and must explain why managed workspace actions are unavailable.

All harness VCS/workspace operations use jj, including repositories with colocated Git metadata. Define ownership for workspace/base/result and coordinate shared repository lifecycle state. Refuse unsafe operations rather than overwrite unrelated dirty work or remove user-owned workspaces. Separate workspaces reduce working-file collisions only; they are not execution sandboxes and do not isolate home files, build caches, services, credentials, or network effects. A clean textual merge is not semantic validation.

Keep conversation branches, worker/task identity, and jj workspaces distinct. Switching the conversation tree does not move a jj revision or workspace.

## Acceptance

- Managed operations require existing jj and work with a temporary jj repository, including colocated Git metadata; no Git-specific orchestration or implicit init/convert path is added.
- The scheduler records and passes explicit assigned working directories and workspace/base/result ownership to workers.
- Shared-directory vs separate-workspace choice is available to delegation; competing repository lifecycle mutations are coordinated rather than silently racing.
- Dirty/unrelated/user-owned workspace state is preserved on failure, cancellation, restart, and cleanup. The harness never deletes a workspace it does not own.
- Integration reports textual conflicts and requires appropriate tests/semantic review; successful merge is not treated as correctness proof.
- Documentation states jj workspaces are not confinement and shell/tool effects remain ordinary OS-user authority.

## How to test

Use only disposable jj repositories. Cover prerequisite errors, colocated metadata, owned workspace create/assign/collect/cleanup, concurrent disjoint/conflicting workers, dirty-state refusal, cancellation/restart, textual and semantic conflict handoff, and preservation of unowned workspaces. No real repository or user workspace is touched.

## Non-goals

No Git orchestration, automatic repository conversion/init, general sandbox, external-effect isolation, fully automatic semantic conflict repair, or conversation-history/file-state rollback.
