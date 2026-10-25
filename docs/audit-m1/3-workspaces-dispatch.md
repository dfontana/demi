# Audit 3: workspaces, dispatch, profiles and capabilities

Scope: DESIGN §9–11, M1 ticket 07, the workspace and spawn path. Method: I read the code and docs, and ran disposable jj 0.46.0 probes (isolated HOME and JJ_CONFIG) with `audit/scripts/ws_probe.sh`. I built nothing. "Verified" means I read it in the code or reproduced it. "Inference" is marked.

## 1. Verdict

The jj core held up. The design called for an intent row before jj, a base resolved to one pinned commit, `--colocate` only for colocated repos, diffs run inside the workspace, and `--ignore-working-copy` against the owner's repo. The code does all of these in 356 lines, and they work. Six concurrent `workspace add --colocate` calls on one repo all succeeded through op-log merges (verified).

M1 under-delivers on the rest of the workspace lifecycle. Only *create* can be reached. Diff, diffstat and forget exist only as library functions. As a result, the dogfood review step has a trap that can lose agent work (verified). Q38's design is fragile: it causes jj churn that the docs don't anticipate.

## 2. Deviations

1. **(medium) Diff and forget are library-only.** §2 and §13 list "jj create, diff, forget" under M1. Verified: `Jj::diff`, `diffstat` and `forget` (workspace.rs:195-233) are called only from tests. The server has no `workspaces.*` methods (server.rs:256-350). `AgentRow.diffstat` is always `None` (registry.rs:551), so the TUI always shows "diff —" (app.rs:1359). Worse than the plan. The code should change: add `workspaces.diff` and `workspaces.forget`, and compute diffstat on settle. Until then, the docs must say these are missing.
2. **(low) The registry `owned` flag is hard-coded and never read.** registry.rs:405-407 inserts `owned=1` at intent time, before Demi has created anything. `WorkspaceRecord` has no `owned` field. The deletion guard depends on whatever its caller passes in (workspace.rs:211-223). This is neutral today because nothing calls the guard, but it will matter in M3.
3. **(low) `jj root` lacks `snapshot.auto-update-stale=false`** (workspace.rs:127-137). It's harmless because it also passes `--ignore-working-copy`, but it breaks §3's "every jj command" rule. No test asserts the flag on any call.
4. **(low) Pi launch flags live in demi-daemon** (attach.rs:90-150). §5 Spawn says they come from "the adapter's `LaunchPlan`". §6 already defers a `HarnessAdapter` trait to M4, so this is neutral. The §5 wording should say so.

## 3. Gaps (owner decisions checked)

1. **Q15 (offer jj first, then a git worktree): honestly deferred to M3** (§2, §13). In M1, a git-only repo makes `jj root` fail, and the agent becomes `Failed`. The failure is asynchronous: `demi dispatch` still prints success (agent.rs:211-214, lib.rs:351). `demi ls` shows only "failed", without the reason. README.md:5 states the git fallback as if it exists. **low**
2. **Q38 (nested base = the parent's `@`): deferred to M2 (gap 30), but M1 silently does something else.** If someone dispatches from inside a Demi workspace, `jj root` returns that workspace, not the owning repo. The new workspace is then grouped under a slug of the workspace path, and its base defaults to `trunk()` (verified by probe and workspace.rs:272-279). **low** for M1. The design problem with Q38 itself is item 4.1.
3. **`--colocate` rule: implemented and tested** for colocated repos, plain repos, and a colocated secondary workspace, where `.git` is a file (workspace.rs:175; tests/workspace.rs:82-168; probe).
4. **Never delete a directory Demi didn't create: the guard is implemented but unreachable.** It requires both `owned` and a path under the workspaces root, and checks before running jj (tested, tests/workspace.rs:184-205). In practice, DOGFOOD step 8 has the owner delete directories by hand. There is no check for unlanded changes anywhere. **medium**
5. **`snapshot.auto-update-stale=false`: implemented** on every `Jj::run` call (workspace.rs:95-100), with the exception in 2.3.
6. **Gap 13 (`--extension` on every launch): implemented and tested.** One function, `pi_plan`, serves both headless and attached launches (attach.rs:108-109). The tests assert the flag on every launch manifest (demi-it attach.rs:275-278 and :677). Real Pi loading it is still unverified (ticket 13).
7. **Gap 14 (`--mcp` exact set): honestly deferred to M2.** However, `SpawnSpec.mcp`, `.profile` and `.limits` are accepted and then silently ignored (only `harness` is checked, daemon.rs:107). **low**
8. **Gap 28 (rate-limit patterns): honestly deferred to M2** (§14 row 28). Today, an exhausted retry becomes `RunStatus::Error` with a notice (codec.rs:435-443). `Stopped{RateLimited}` exists as a type, but nothing produces it, and there's no `rate_limit.patterns` config. An M1 run can't show a rate limit correctly. **low**
9. **Profiles: missing, and the docs contradict each other.** The §2 table puts "profiles from `~/.pi/agent/agents/*.md`" in the MVP (M1) column, while §13 puts profiles in M2. No ticket implements them. **low**
10. **(low) Two §9 and Default F items are missing.** There's no not-a-repo badge, and the root can't be configured (there's no config file).
11. **(low) A crash can leak a workspace.** If demid dies after `jj workspace add` succeeds, reconcile marks the row `failed` (daemon.rs:176-186). The jj workspace and git worktree stay in the owner's repo, and nothing can remove them.

## 4. Design stress

1. **(high) Q38 on a live `@` keeps child workspaces stale.** Verified by probe. I based child w2 on parent w1's snapshotted `@`. Then the parent edited, and something snapshotted it. Demi's own diffstat would do that, because it runs inside the workspace. jj then rebased w2 automatically. After that, Demi-style `jj diff` in w2 fails with "The working copy is stale" (because auto-update-stale is off), and the pinned-base diff of `demi-w2@` counts the parent's later files (b.txt, d.txt) as the child's work. As written, Q38 makes every nested worker stale every time its parent is snapshotted, and its diffstat wrong. See 6.1.
2. **(high) The owner's repo shows agent work only after a snapshot inside the workspace.** Verified: after the agent wrote b.txt, the owner's `jj diff -r demi-w1@ --stat` showed 0 files until a jj command ran inside w1. Nothing in M1 snapshots agent workspaces, because diffstat isn't wired. DOGFOOD step 7 tells the owner to review with `jj log` and `jj diff -r <change>` from their own repo, and step 8 tells them to delete the directory. Following both as written can merge an empty change and then delete the real edits. (Inference: an agent that runs jj commands in its own workspace would avoid this by accident.)
3. **(medium) Polling diffstat will spam the op log.** Each diff that finds changes writes a jj operation to the owner's op log. §9 doesn't say how often to poll. Computing on settle limits this (inference).
4. **(low) `--base @` is misleading.** `resolve` always uses `--ignore-working-copy` (workspace.rs:117-124), so `@` means the owner's last-snapshotted `@`. Any mutable base also hits the staleness in 4.1.
5. **(low) MCP `inherit` is defined only for a Pi parent's bridge (gap 29).** It's undefined for a human dispatch through the CLI or TUI. The §5 `SpawnSpec` comment says demid resolves `mcp` to names, which contradicts gap 29's env handoff. The `env` field (attach.rs:119) does fit the snapshot handoff.
6. **(low) Agents can already dispatch without limits.** Agents receive `DEMI_SOCKET`, and the `demi` CLI is on PATH. The CLI doesn't attribute `DEMI_AGENT_ID` as a parent, and `max_depth` isn't enforced, so an agent's own dispatches would run unparented and unlimited. The M2 foundations are present: `depth`, `Role::Director`, `Lifecycle::Queued` and the parent env vars.
7. **(low) Later milestones fit.** M5 works because each daemon runs jj on its own host. M4 needs the launch-plan move in 2.4. Nothing checks the jj version, and behaviour is verified only on 0.46.0.

## 5. Spirit

The code is lean and true to §1–2, with no over-engineering. The under-delivery is in workflow 6 (Review → forget): M1 hands the owner manual jj steps that contain the trap in 4.2. `jj log` will also show `demi-<26-character ULID>@`, not `w1`.

## 6. Discussion points

1. **Q38 base.** Recommendation: at a nested dispatch, checkpoint the parent first (snapshot, then `jj new` in its workspace), and base the child on the now-immutable `@-`. The alternatives are accepting the staleness and drift, or a `jj duplicate` copy. Checkpointing changes the shape of the parent's history, so this is the owner's call.
2. **Before the dogfood run:** wire `workspaces.diff` and `forget`, plus diffstat on settle, or at minimum fix DOGFOOD steps 7–8 (see 7.1). Recommendation: wire them. They are small, and they remove a work-loss trap from the exit scenario.
3. **Spec fields that aren't implemented yet.** Reject `profile`, `mcp` and `limits` until they work, so the M2 bridge doesn't believe they are honoured. Recommendation: reject.

## 7. Doc-only fixes

1. **(high) DOGFOOD step 7:** add "run `jj st` inside the workspace (path from `demi ls --json`) before reviewing it from your repo." **Step 8:** confirm the change is merged before deleting the directory.
2. **(medium)** The §2 table and §13 M1 list: diff and forget aren't reachable. Move "profiles" out of M1. Delete "headless extension exclusions", which contradicts Q12 and gap 15.
3. **(low)** README.md:5 and :12: the git fallback isn't built, and the status line is stale. §5's workspaces DDL: no `mode` or `git_branch` columns; it has `base_commit` and `colocated`. §5 Spawn: `LaunchPlan`. M1.md: give the ticket-06 follow-up `workspaces.*` an owner.

Scratch files: audit/scripts/ws_probe.sh. I've deleted the probe sandbox.
