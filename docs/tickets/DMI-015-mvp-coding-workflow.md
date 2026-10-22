# DMI-015 — MVP coding workflow and redesign acceptance gate

- **Phase / priority:** 1 MVP exit gate / P0
- **Status:** In progress — **ready, not run or accepted.** DMI-031–042 are Done within their bounded component contracts. DMI-043 is a separate owner-authorized Codex subscription-auth feature; it is not a dependency or evidence for this gate. This handoff does not authorize the formal DMI-015 test. Component validation, earlier legacy/offline acceptance, and removed CLI-only tests do not substitute for this integrated gate.
- **Depends on:** [DMI-031](done/DMI-031-native-tool-trust-policy.md), [DMI-032](done/DMI-032-emissary-delegation-and-advisors.md), [DMI-033](done/DMI-033-model-pool-and-session-defaults.md), [DMI-034](done/DMI-034-jj-workspace-coordination.md), [DMI-035](done/DMI-035-native-file-tools.md), [DMI-036](done/DMI-036-unix-shell-and-output-artifacts.md), [DMI-037](done/DMI-037-conversation-tree.md), [DMI-038](done/DMI-038-automatic-context-compaction.md), [DMI-039](done/DMI-039-interruption-recovery-ui.md), [DMI-040](done/DMI-040-lazy-skills-and-prompts.md), [DMI-041](done/DMI-041-slash-command-discovery.md), [DMI-042](done/DMI-042-tui-first-cli-retirement.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Deliver and validate one reproducible TUI-first coding workflow under ADR-0005: the foreground emissary remains conversationally available while an in-process worker inspects/changes a disposable workspace using native file tools, runs an ordinary Unix-shell test, and returns ordered, truthful results. The integrated test must compose the accepted model/session routing, branch/context behavior, resources/picker, and paused interruption/recovery behavior where these form part of the vertical. This ticket is the integrated DMI-015 acceptance gate. DMI-043 is a separate bounded feature and does not change or satisfy this gate.

<a id="dmi-015-readiness-matrix"></a>

## Readiness matrix — ready, not executed

All DMI-031–042 component tickets are accepted, and the pre-DMI-043 source checkpoint passed its recorded validation. The matrix below records which accepted evidence is reusable and what DMI-015 must still establish **in one cohesive deterministic acceptance test**. Individual suites do not satisfy the last column.

| Concern | Accepted component evidence to reuse | DMI-015 must still demonstrate together |
|---|---|---|
| Launch and public surface | `crates/demi-cli/tests/launch.rs`; current `demi --help` in the implementation handoff | Launch actual TUI with default scripted provider; paused startup; no work until explicit input/continuation; current `demi [OPTIONS]` launch flags and absence of retired commands without opening/adopting real state. |
| Foreground and delegated work | `crates/demi-core/tests/tasks_runtime.rs`, `delegation_runtime.rs`, provider routing fixtures | A gated child runs substantive work while the foreground accepts/responds to input; receipt is not called completion; exact task/run/model/cwd/provenance and worker/fan-out bounds remain correct. |
| Native inspect/edit/test | `crates/demi-workspace/tests/native_files.rs`, `native_runtime.rs`, `task_execution.rs`, `managed_jj.rs` | The worker reads/creates/edits a nested temporary file, runs a bounded ordinary shell test in its assigned cwd, and reports exact exit and bounded output/artifact evidence with complete call/result identity. No per-operation grant/review/dispatch occurs. If managed jj is exercised, use a disposable existing repository and owned target; require semantic validation. |
| Conversation branches | `crates/demi-core/tests/conversation.rs`, `stop_continuation.rs`, `stopped_ancestor.rs` | A fork/edit leaves the draft unsent; active context is branch-relative; navigation/activation does not rewind files/jj, replay effects, retarget running work, or lose provenance. Include the exact stopped-ancestor case: fork before the second cancellation notice, then prove one fresh valid provider turn, unchanged originals/results/Unknown evidence, complete pairs, and no fake ToolResult or replay. |
| Automatic/focused compaction | `crates/demi-core/tests/automatic_compaction.rs`, `crates/demi-cli/src/tui_compaction_tests.rs` | A deterministic selected model budget triggers compaction in the next real provider projection. Assert exact active-branch source/hash/model metadata, original transcript/tree/effects unchanged, complete recent suffix/pairs, and no abandoned-branch content. Exercise bounded failure/unavailable/interrupted summary behavior and focused `/compact` without silent loss. |
| Skills, prompts, picker | `crates/demi-cli/src/resource_runtime/tests.rs`, `scripts/smoke_tui.py` | Temporary user/project text resources retain provenance; skill inspection is lazy; template preview stays unsent; picker only appears for a leading slash, inserts before a later submit, and dismissal does not submit or schedule work. |
| Paused recovery and uncertainty | `crates/demi-core/tests/guided_recovery.rs`, `recovery_managed.rs`, `native_recovery.rs`; `crates/demi-cli/src/tui_recovery_tests.rs`; `scripts/smoke_tui.py` | Same-version reopen launches no provider/tool/maintenance work. Include explicit Stop, linked Retry or agent investigation in the vertical; old Unknown/evidence remains unchanged, the fresh attempt is distinct, late old results are fenced, and activity labels match the accepted/unpaused state. Missing ephemeral logs do not convert known outcomes into Unknown. |
| Trust/platform boundaries | Accepted Linux fixtures and [Security](../SECURITY.md) | Describe ordinary OS-user authority truthfully (cwd is not confinement); no dollar-cap/rollback/orphan-containment claims. Keep unvalidated macOS capabilities fail-closed and state platform limits accurately. |

These are semantic requirements, not prescribed test API names or a demand to reimplement every component fault-matrix case. Reuse focused suites as support; only a single cohesive end-to-end fixture establishes the integration gate.

## Current implementation handoff

- The public product is `demi [OPTIONS]`, defaulting to a deterministic, zero-network TUI; it has no `tui`, `demo`, or legacy administration subcommand. The current flags and exact help are preserved in [STATUS](../../STATUS.md#current-acceptance-and-validation) and `/tmp/demi-simplification-validation/help.txt`.
- TUI startup is paused. Explicit input to the visible target or `/resume` continues that conversation. `/direct` changes the foreground role for subsequent work in this session only. Workers are in-process tasks, not agent subprocesses.
- DMI-031–042 are accepted Done within bounded contracts. The final six-check validation and review history are recorded in [STATUS](../../STATUS.md#consolidated-dmi-037-042-acceptance-2026-10-22). The consolidated review's round-3 verdict remains **CHANGES_REQUIRED**; all findings are closed by fixes and a separate narrow LOW-finding verification, not by recharacterizing round 3 as CLEAN.
- The scripted provider and scripted summary fixture are not semantic coder-quality tests. OpenAI/provider selection is a separate external-network/cost choice and is not required or authorized for this gate.
- Older unsupported storage is preserved and rejected without automatic deletion, conversion, or old-grant authorization. Same-version reopen correctness is required; legacy CLI/API compatibility is not.

## Formal next action — ready, not authorized or run

**The DMI-015 deterministic test remains unrun and is not the current authorized action.** DMI-043 is the separate active feature task; do not treat it as this test, a prerequisite, or acceptance evidence. Only after separate authorization, use a disposable current-format database and temporary workspace/resource roots, deterministic eligible model/provider fixtures and synchronization barriers, and no credentials, external network, live provider, real user checkout/database, or old-schema conversion fixture. Then record the exact test/command, observed results, reviewer outcome, limitations, and any unresolved finding in this ticket and `STATUS.md`. Do not infer success from component suites or the historical `mvp_workflow` CLI fixture, which DMI-042 retired. Do not advance to DMI-016+, mark DMI-015 Done, or claim MVP/Self-host completion until the cohesive gate and its required review/validation are separately authorized and pass.

## Acceptance

- One deterministic offline end-to-end test composes the redesigned launch, foreground/delegation, native inspect/edit/shell-test, ordered result, branch/context, resource/picker, and paused recovery behavior required by the readiness matrix.
- The emissary remains available while a child runs; a receipt is not completion; exact worker identity/model/directory/provenance/input ordering and run/generation fencing survive tested race/restart boundaries.
- The worker's temporary file and shell test produce observed, bounded, paired results without per-operation approval. Effects are not repeated by navigation/reopen; original transcript/tree/evidence is preserved.
- Reopen is paused; explicit recovery preserves the old uncertain attempt and creates a linked new attempt or stops without claiming rollback. Late results cannot attach to or overwrite the new generation.
- Unsupported formats and retired CLI options do not trigger conversion, deletion, compatibility shims, or adoption of old authorization.
- No MVP/Self-host promotion occurs until the integrated test, required review, and validation evidence pass. Linux results do not establish macOS parity.

## Historical evidence retained

The original scripted/permission-gated offline workflow gate remains historical evidence for its original behavior only. Its former live/manual authorization and missing-key record are history, not this ticket's next action or authorization. Legacy CLI fixtures removed by DMI-042 are not acceptance evidence or compatibility requirements.

## Non-goals

This ticket is not security certification, live-provider authorization, a dollar-limit guarantee, a sandbox claim, a migration/backward-compatibility gate, or a replacement for component-specific DMI-031–042 tests. Do not mark MVP complete from component test totals or the historical workflow.
