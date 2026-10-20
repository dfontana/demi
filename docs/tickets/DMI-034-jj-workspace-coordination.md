# DMI-034 — jj workspace coordination for delegated work

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** In progress
- **Depends on:** [DMI-031](done/DMI-031-native-tool-trust-policy.md), [DMI-032](done/DMI-032-emissary-delegation-and-advisors.md), [DMI-036](done/DMI-036-unix-shell-and-output-artifacts.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md)

## Accepted first slice — execution-directory assignment (2026-10-20)

The execution-directory assignment seam is accepted within this bounded first slice; **DMI-034 remains In progress**. The reviewed source revision is `vosutpzp` / `5917ba1de5c6`. See the [detailed STATUS evidence](../../STATUS.md#dmi-034-execution-directory-first-slice-accepted-2026-10-20).

`TaskExecution` pins an absolute UTF-8 cwd (maximum 1,024 raw bytes and 4,096 bytes after JSON-in-JSON encoding) by task epoch. Persisted `native_run_contexts` binds native dispatch to the exact run assignment and attempt, rather than the agent's latest row. New tasks inherit the assigning run's directory; relative paths resolve against it, not process cwd. Reuse/Retry preserves cwd, role and model; paused reopen preserves the pin. The actual stateless NativeFile and Shell hosts use that cwd per dispatch. Cwd is ordinary execution context, not confinement: outside-cwd paths remain available under OS authority.

Directory resolution runs in a retained joined worker after a private preparation intent is committed and outside SQLite transactions. Foreground turns, unrelated finalization, cancellation and fencing continue while preparation is blocked; capacity remains held until join, and late assignments are rejected. A non-returning OS filesystem call can still delay joined shutdown indefinitely. Missing, non-directory, and retargeted-symlink paths are bounded denials; same-name directory replacement and post-check path races are not filesystem CAS/inode pinning.

Fresh independent Sol xhigh review round 2 returned exact **CLEAN** after one fix round for the round-1 HIGH finding: synchronous preparation in the supervisor join branch blocked foreground progress. Parent-observed Linux validation passed all six checks: Rust 1.96.1 fmt, strict workspace Clippy, **672 workspace tests / 17 ignored**, build, real Unix PTY smoke, and Rust 1.89.0 **282 core tests**. Detailed manifests/log paths and separately scoped worker results are in STATUS. No macOS execution, live provider, credentials, external network, or real user workspace/database was used.

The remainder of DMI-034 is still open: existing-jj prerequisite handling; workspace/base/result ownership; owned create/assign/collect/integrate/cleanup; coordination of shared lifecycle mutations; preservation of dirty/unowned state; and conflict/integration handoff. Partial managed-jj source is present in current working change `tyzworks`, but has not been validated or reviewed and is not accepted. Unsupported older task storage is clearly rejected without migration or deletion. This slice does not implement the full DMI-039 recovery UI/new linked unsafe-effect Retry, DMI-015, MVP, or backlog. **Next:** finish the partial managed-jj source and deterministic tests, obtain full validation and fresh review, then record any bounded acceptance separately.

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
