# DMI-037 — Branch-aware conversation tree

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** **Done (2026-10-22) within bounded scope.** The exact stopped-ancestor finding was repaired, the three-round consolidated review history is preserved, and the sole final LOW UI-state finding received a separate narrow exact-CLEAN closure verification. See [current acceptance and review history](../../../STATUS.md#consolidated-dmi-037-042-acceptance-2026-10-22).
- **Depends on:** [DMI-014](DMI-014-client-command-event-api.md), [DMI-032](DMI-032-emissary-delegation-and-advisors.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../../decisions/0002-durability-and-effects.md), [Architecture](../../ARCHITECTURE.md)

## Deliver

Add a branch-aware transcript navigator, requested double-Escape entry gesture, and a discoverable TUI action. Preserve prior conversation branches. Editing/selecting an earlier user message creates another conversation path; selecting an existing lateral path restores that path's conversation context. Only the active path supplies normal model history; abandoned branches are not silently injected.

Branches are conversation history only. Navigation/activation does not restore or modify files, move jj revisions/workspaces, replay tools, or reverse effects. Make divergence between historical messages and current workspace state apparent. A conversation branch, worker/task, and jj workspace are distinct identities.

Browsing history does not stop or retarget work. Before activating another execution branch, wait for affected workers to finish or obtain an explicit user stop; never quietly cancel workers when opening or browsing the tree. Resolve event/result attachment and branch quiescence before activation. New workers use fresh branch-local context by default; old workers/history remain inspectable. Explicitly importing old findings retains source/task/branch provenance. Reusing a worker within the active branch remains the emissary's choice.

## Acceptance

- User can enter the tree with double Escape and a discoverable action; editor/modal Escape handling remains deterministic.
- New branches preserve their source path and laterally selected branches restore their own conversational history without injecting abandoned branches.
- Branch selection and edit do not restore filesystem/VCS state, rerun effects, or imply rollback; UI communicates the conversation-only boundary.
- Browsing history leaves workers running and attached to their original task/branch. Activation is blocked until affected workers complete or the user explicitly stops them; queued input/results are not silently redirected.
- New branch workers receive fresh context by default; imported findings carry provenance and remain distinguishable from current branch messages.
- Durable navigation survives restart and result races without cross-branch attachment or loss of known outcomes.

## How to test

Use a disposable Store and deterministic worker barriers. Test fork/edit/lateral selection, active-path provider projection, browsing during a running worker, activation blocked until finish/explicit stop, result arrival during browsing, old branch inspection, fresh worker context, provenance-preserving import, restart, and unchanged files/jj/effect ledger. Include TUI keyboard/modal Escape cases; no real workspace or provider is used.

## Non-goals

No filesystem snapshot/restore, VCS revision checkout, tool replay, effect rollback, automatic worker cancellation, automatic abandoned-branch context injection, or durable branch-to-jj mapping.

## Historical implementation and final review handoff — unaccepted at that checkpoint (2026-10-20)

This preserved source checkpoint was `xmxszsuuksnt` / `456c4395d228`, atop the then-accepted DMI-034 base `070a90d14658`. At that time the ticket was unaccepted; the later repair and bounded acceptance below supersede that status. The original findings and verdict remain historical evidence.

The implementation provides durable `{root_id, branch_id, activation_epoch}` fencing, immutable ordered path membership, inert fork-before-USER behavior, active-path-only provider projection, explicit Wait/Stop/Cancel activation with retained host/preparation joins, paused activation, branch-local task/input/model/mail/execution identity, and exact-provenance findings import. `/tree` and double Escape share the foreground-aware tree UI. Conversation navigation does not rewind files, jj, or effects. Storage user_version is 11: only empty new version 0 and current 11 are accepted; nonempty unsupported older formats are rejected with existing data preserved, without migration, conversion, or deletion. The full projection fails explicitly at its 64-entry/64-KiB limit rather than silently evicting a prefix; complete tool-call/result pairs remain paired.

### Review history and unresolved finding

An initial review attempt stopped on usage limits and returned **NO VERDICT**; it is not a numbered round. Round 1 produced four findings, all fixed in its fix round: worker/historical `/import` could execute with a hidden foreground; Stop permanently cancelled the conversation; tree entry from a worker used invalid USER boundaries; nonempty version-0 storage could be modified. Round 2's one finding was fixed in the last allowed fix round: the immutable first terminal result could remain `error`, so `task_results.status='cancelled'` was not proof of Stop. The durable cancellation event now carries exact task epoch/attempt and projection requires that exact Stop proof; first errors, Unknown effects, and old observations are not rewritten.

Fresh independent Sol xhigh round 3 returned **CHANGES_REQUIRED** after two fix rounds. This is final/report-only for this cycle; no third fix round was taken. **R1 — MED (`crates/demi-core/src/store/context.rs:193`):** the stopped-proposal projection additionally requires the originating agent task epoch to advance. This rejects an exact epoch-1/attempt-1 Stop proof when an accepted branch fork inherits the stopped proposal but the old source agent remains at epoch 1. Actual Runtime/public-API reproduction (three runs): delegate two gated workers, enter `request_input`, Stop; worker cancellation appends two USER-role notices after the unmatched proposal. Fork before the second notice succeeds because `store/conversation.rs:246` checks only the immediately preceding message. Explicit activation and Send then leave the new fork `NeedsAttention` with `InvalidRequest`; provider-call count does not advance. The valid branch cannot continue unless the abandoned source advances, which is unacceptable.

The next separate repair must recognize only an **exactly proven stopped ancestral proposal relative to the fresh executing foreground**, preserving branch ancestry, source identity, task epoch/attempt, and exact Stop-event proof. It must not require the source epoch to advance or broaden acceptance to arbitrary errors/interruption. Add a Runtime/public-API regression for fork-before-second-notice; assert exactly one fresh valid provider turn, unchanged original source/results, retained complete pairs, and no fabricated ToolResult or old-work replay. This is the required next action, not a fix made by this documentation handoff.

### Final validation evidence and limits

Parent-observed Linux validation on the source checkpoint passed all six checks: Rust 1.96.1 formatting; strict workspace/all-target Clippy (`-D warnings`); **702 locked workspace tests / 17 ignored**; workspace build; real Unix PTY smoke; and Rust 1.89.0 `demi-core` **301 tests**. Manifest/logs: `/tmp/demi037-final-parent-validation/results.json` and `fmt.log`, `clippy.log`, `workspace.log`, `build.log`, `pty.log`, and `core-msrv.log`; `source-hashes.json` covers 152 source/manifest paths. Earlier 688/289 and 697/296 passes are historical. Passing checks do not clear R1 or accept DMI-037.

No macOS execution/parity, live provider, credentials, external network, real user workspace/database, migration, conversion, or automatic deletion was claimed at this historical checkpoint. At that time DMI-038/039/042 were still Planned; their later accepted status is recorded in the current handoff. DMI-015 and MVP remain open.

<a id="bounded-acceptance-2026-10-22"></a>

## Bounded acceptance — 2026-10-22

DMI-037 is **Done within its bounded conversation-tree contract**. The final source batch repairs the exact stopped ancestral proposal projection relative to the fresh executing foreground: it retains source identity, ancestry, task epoch/attempt and durable Stop proof, without requiring the abandoned source epoch to advance and without accepting arbitrary errors/interruption. The required fork-before-second-cancellation-notice Runtime regression proves one fresh valid provider turn while preserving original source/results and uncertainty, complete pairs, and no fabricated ToolResult or old-work replay.

The complete source batch also passed the final six parent-observed Linux checks recorded in [STATUS](../../../STATUS.md#current-acceptance-and-validation). The consolidated round-3 report-only **CHANGES_REQUIRED** verdict and its five findings remain preserved as historical review history; R1–R4 were resolved in the implementation, and R5 was fixed and checked by a separate narrow independent Sol xhigh exact-CLEAN verification. This was not a fourth broad review and does not reclassify round 3 as CLEAN. No macOS parity, live provider, credential/network use, migration, automatic deletion, sandbox, rollback, or real user-data validation is claimed.
