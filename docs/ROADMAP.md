# Demi roadmap and work index

Read [STATUS.md](../STATUS.md), then the selected ticket and its design references. [ADR-0005](decisions/0005-low-friction-tui-and-native-execution.md) is the accepted replacement product contract; [architecture](ARCHITECTURE.md) and [security](SECURITY.md) distinguish that target from shipped behavior. [BOOTSTRAP-CONTRACT.md](BOOTSTRAP-CONTRACT.md) describes legacy implementation behavior; [LEGACY-CLI.md](LEGACY-CLI.md) preserves historical commands and explicitly marks retired TUI flags as non-runnable. Neither is a requirement to preserve obsolete administration UX.

**Historical scope:** the 2026-10-18 cleanup revision changed planning/documentation and removed a redundant experiment, not runtime behavior. A later implementation wave has since added partial ADR-0005 product behavior and native tools; see the current status below. Phase 1 remains open. No new live-provider or credential authorization is implied.

**Host scope: Linux and macOS only. Windows is out of scope.** Historical registered-workspace filesystem/Process validation is Linux-only; replacement native file/shell behavior on macOS is unvalidated, with no parity claim. Core MSRV remains Rust 1.89; application/adapters and the retained Wasmtime workspace are validated on 1.96.1.

## Current state — ADR-0005 implementation in progress

- **DMI-001–014, DMI-031–036, DMI-040–041: Done and [archived](tickets/done/README.md)** within their bounded contracts (22 tickets total). The accepted redesign increments cover the host-owned native role/policy core, foreground delegation/advisors/limits, model pool and assignment routing, managed existing-jj coordination, ordinary file/shell adapters, lazy text-resource discovery/editor integration, and contextual picker/TUI integration; they do not accept DMI-015 or the integrated MVP.
- **DMI-015: In progress.** Its prior offline workflow gate remains historical. The redesigned integrated workflow and acceptance are still open; the old missing-key/manual approval workflow is held, not the next action.
- **DMI-031: Done, bounded scope.** The host-owned native role/policy core passed fresh independent Sol core review CLEAN in round 2 (two reviews, one core fix round) and parent-observed Linux workspace/core validation. Native file/shell adapter acceptance remains separate under DMI-035/036; no macOS parity or sandbox claim is made.
- **DMI-035 and DMI-036: Done within bounded scope.** A fresh independent Sol xhigh review of the repaired tree returned exact CLEAN in round 3 after two test-only fix rounds; the prior CHANGES_REQUIRED findings (capture-path substitution, shared macOS source portability, and control-character cursors) are resolved and preserved as historical evidence. Linux parent validation passed; no macOS run or parity claim is made. See the [current acceptance and validation handoff](../STATUS.md#bounded-native-repair-acceptance-2026-10-19).
- **DMI-033: Done within bounded scope.** Pool/presets, durable model pins, per-assignment routing, and TUI model controls are accepted. Exact identity restoration resolves the historical LOW public `restore_assignment_pin` finding. Fresh Sol xhigh review returned exact CLEAN in round 3 after two test-only fix rounds; see the [current acceptance and validation handoff](../STATUS.md#bounded-native-repair-acceptance-2026-10-19).
- **DMI-040: Done, bounded scope.** Conventional user/project text metadata discovery, lazy skill/companion inspection with provenance, editor-only prompt expansion and scrollable unsent preview, picker support, and restart-only refresh passed fresh independent Sol xhigh review CLEAN in round 2 after one fix round. Linux parent validation passed; resource discovery fails closed on macOS, which was not run. This does not accept DMI-015.
- **DMI-041: Done, bounded scope.** The contextual picker and ordinary TUI integration passed input-unit/PTY validation; fresh Sol adapter review round 2 included the TUI integration and reported no TUI findings. This does not accept DMI-015.
- **DMI-032: Done within bounded scope.** Core/CLI/provider orchestration, delegation/advisors, model routing, and TUI session limit controls are accepted (defaults 4 workers/fan-out 4, finite ceiling 32, reserved foreground capacity, advisors counted). The historical MED input-projection finding is resolved by validating before projection. Fresh Sol xhigh review returned exact CLEAN in round 3 after two test-only fix rounds; see the [current acceptance and validation handoff](../STATUS.md#bounded-native-repair-acceptance-2026-10-19).
- **DMI-034: Done within bounded scope.** The accepted execution-directory seam remains a separate historical acceptance (Sol xhigh round-2 exact CLEAN; parent validation 672 workspace tests / 17 ignored and 282 core tests). The full managed-jj lifecycle then received fresh independent Sol xhigh round-2 exact CLEAN after one fix round and parent-observed Linux validation: fmt, strict Clippy, **685 workspace tests / 17 ignored**, build, Unix PTY smoke, and **287 core MSRV tests**. Review-finding history and limits are in the [current DMI-034 handoff](../STATUS.md#dmi-034-managed-existing-jj-lifecycle-accepted-2026-10-20). **DMI-037 is implemented and parent-validated but remains In progress and UNACCEPTED:** final independent round-3 report-only review returned CHANGES_REQUIRED for a MEDIUM stopped-ancestral-proposal predicate defect. Do not start dependent DMI-038 until the separate repair, fresh review, and full validation pass; details are in the [DMI-037 handoff](../STATUS.md#dmi-037-final-review-report-only-2026-10-20). **DMI-039 and DMI-042 remain Planned.** The TUI-specific legacy workspace/process flags and `/code`, `/fanout`, `/spawn` parser paths have been removed as part of the breaking replacement; this is not completion of DMI-042, whose legacy owner CLI retirement remains open. DMI-015 is the integrated gate and remains In progress.
- **DMI-016–030: Planned.** Their contracts/dependencies have been reconciled with the new native policy; alternative clients, self-hosting and production extensions remain later work.
- Rig's standalone source, lockfile and CI lane are retired after comparison with production provider fixtures; [findings](research/rig-spike.md) remain historical. The [Wasmtime proof](research/wasmtime-spike.md) and its CI lane remain because no production component host supersedes them.

See the [ticket index](tickets/README.md) for the complete active/archive split and the [last runtime acceptance](../STATUS.md#process-product-and-offline-mvp-acceptance) for scoped evidence. Prior test totals do not prove the redesign.

## Milestones and ordering

### 0. Foundation — scripted durable core and responsive TUI (complete)

Original DMI-001–003 delivered a reproducible scripted kernel/TUI and crash/control validation. DMI-004–014 extended that foundation within explicitly bounded contracts. Their Done status is preserved; replacement work is tracked separately rather than rewriting completed acceptance.

**Archive:** [DMI-001–014](tickets/done/README.md). Historical native permissions, approval dispatch and operator closure remain shipped implementation details, not the intended user interaction or compatibility requirements for the replacement.

### 1. MVP — low-friction TUI coding agent (in progress)

The foreground emissary stays conversationally available while in-process workers perform substantive tasks. Ordinary native work uses the OS user's authority without per-action approvals; the default emissary's restricted palette is a role boundary, not a sandbox. Direct-work mode and model/worker-limit overrides are session-only. Preserve durable intent, honest uncertainty, ordering and fencing while replacing operator rituals. This is a breaking MVP replacement: old CLI/API/database/config compatibility and migration are not gates; unsupported old formats may require new disposable state, never automatic deletion or reinterpretation of old approvals as authorization.

| Ticket | Bounded work | Status |
|---|---|---|
| [DMI-031](tickets/done/DMI-031-native-tool-trust-policy.md) | Native trust/role policy core (bounded acceptance) | Done |
| [DMI-033](tickets/done/DMI-033-model-pool-and-session-defaults.md) | Eligible models, explicit default/cheap presets and TUI overrides | Done — bounded scope |
| [DMI-032](tickets/done/DMI-032-emissary-delegation-and-advisors.md) | Available foreground, worker reuse, full-tool advisors and admission limits | Done — bounded scope |
| [DMI-035](tickets/done/DMI-035-native-file-tools.md) | Useful ordinary-authority read/create/edit/search tools | Done — bounded scope |
| [DMI-036](tickets/done/DMI-036-unix-shell-and-output-artifacts.md) | Unix shell, inherited environment, optional deadline and uncapped ephemeral logs | Done — bounded scope |
| [DMI-034](tickets/done/DMI-034-jj-workspace-coordination.md) | Delegated jj-only workspace ownership/integration | Done — bounded managed existing-jj lifecycle |
| [DMI-037](tickets/DMI-037-conversation-tree.md) | Branch navigation and execution-activation fencing | In progress — implemented, all six Linux checks pass; unaccepted after final report-only CHANGES_REQUIRED (one MEDIUM) |
| [DMI-038](tickets/DMI-038-automatic-context-compaction.md) | Automatic source-bound compaction and `/compact` | Planned |
| [DMI-039](tickets/DMI-039-interruption-recovery-ui.md) | Paused reopen; Retry, Stop or agent-led investigation | Planned |
| [DMI-040](tickets/done/DMI-040-lazy-skills-and-prompts.md) | Automatic text discovery, lazy skill bodies and editor templates | Done — bounded scope |
| [DMI-041](tickets/done/DMI-041-slash-command-discovery.md) | Contextual slash picker with insert-before-execute behavior | Done |
| [DMI-042](tickets/DMI-042-tui-first-cli-retirement.md) | Retire public administration only after TUI replacements work | Planned |
| [DMI-015](tickets/DMI-015-mvp-coding-workflow.md) | Integrated redesigned coding/delegation/recovery acceptance | In progress — implementation dependencies open |

**MVP exit:** deterministic TUI/runtime fixtures prove the integrated inspect → delegate/edit → shell/test → report workflow, conversational foreground availability, limits, branches, compaction and interruption recovery. No native grant/approval/dispatch/ledger-ID/call-repair rituals in normal use. Preserve old uncertainty when retrying as a new attempt. Backward compatibility with old CLI/API/database/config formats and old-schema conversion are not MVP gates; unsupported old state may require new disposable state, but is never automatically deleted or treated as authorization. Any later live acceptance requires fresh bounded authorization and disposable data. See DMI-015 for the actual gate.

### 2. Self-host — dogfood Demi on Demi (planned; after MVP)

| Ticket | Work | Status |
|---|---|---|
| [DMI-016](tickets/DMI-016-alternative-frontend.md) | Independent local frontend/API consumer | Planned |
| [DMI-017](tickets/DMI-017-self-host-dogfood.md) | Bounded Demi-on-Demi task, steering and recovery | Planned |
| [DMI-018](tickets/DMI-018-runtime-install-performance-baseline.md) | Install, backup/restore and measured runtime baseline | Planned |

**Exit:** sanitized evidence from a reviewed Demi-on-Demi task, native operation under the new policy, delegation/recovery, a non-Ratatui client and backup/restore. Review is quality control, not a resurrected native per-operation approval requirement. Record workloads/environment before making performance claims.

### 3. Full — replaceable semantic frontend and portable extensions (planned; after Self-host)

| Ticket | Work | Status |
|---|---|---|
| [DMI-019](tickets/DMI-019-versioned-wit-tool-host.md) | Production tool WIT, capability manifest and authoring kit | Planned |
| [DMI-020](tickets/DMI-020-wasm-provider-world.md) | Wasm provider streaming world | Planned |
| [DMI-021](tickets/DMI-021-host-neutral-ui-contract.md) | Host-neutral semantic UI, dialogs and actions | Planned |
| [DMI-022](tickets/DMI-022-wasm-input-adapter.md) | Wasm input/editor adapter | Planned |
| [DMI-023](tickets/DMI-023-wasm-renderer.md) | Whole-application semantic views and result renderers | Planned |
| [DMI-024](tickets/DMI-024-wasm-skill-resources.md) | Wasm skill/resource source | Planned |
| [DMI-025](tickets/DMI-025-todo-capability.md) | Durable Todo/task capability and UI | Planned |
| [DMI-026](tickets/DMI-026-helix-editor.md) | Helix-style modal editor workflow | Planned |
| [DMI-027](tickets/DMI-027-mcp-capability.md) | Separately configured/permissioned MCP registry/tools | Planned |
| [DMI-028](tickets/DMI-028-marketplace-packages-trust.md) | Packages, provenance and trust | Planned |
| [DMI-029](tickets/DMI-029-extension-parity-security-suite.md) | Full-view parity and cross-boundary security | Planned |
| [DMI-030](tickets/DMI-030-release-performance-install.md) | Packaging, dependencies and measured performance | Planned |

Future Wasmtime/WIT guests retain no ambient authority, versioned contracts and per-call grant checks. Native OS-user authority does not authorize plugins, executable discovery, MCP startup or an untrusted RPC boundary. Guests return semantic views/actions, not terminal escapes; keep native fallbacks and the core independent of frameworks/providers.

## Dependency graph (summary)

Ticket-level dependency lists are authoritative; the complete graph is acyclic. Completed dependencies are omitted below.

```text
031,033 -> 032
031 -> 035,036
031,032,036 -> 034
032 -> 037,040
033,037 -> 038
031,032,035,036 -> 039
041 can start independently against the existing Client
031-041 -> 042
031-042 -> 015
015 -> 016; 015,016 -> 017 -> 018
018 -> 019 -> later extension tickets
018,028,029 -> 030
```

DMI-031–036, DMI-040, and DMI-041 are Done within bounded scopes. Fresh independent Sol xhigh review returned exact CLEAN for DMI-032/033/035/036; all five prior findings are resolved and preserved as historical review evidence. Parent-observed validation for those components passes Rust 1.96.1 fmt/strict Clippy/**655 workspace tests (17 ignored)**/build/Unix PTY and Rust 1.89.0 **274 core tests**; this does not accept DMI-015. Results are in the [native acceptance handoff](../STATUS.md#bounded-native-repair-acceptance-2026-10-19). DMI-034's earlier execution-directory seam remains separately accepted (672 workspace / 17 ignored; 282 core tests); the full managed-jj acceptance is separately recorded with fresh round-2 exact-CLEAN review and parent validation of 685 workspace / 17 ignored and 287 core tests. See the [full DMI-034 handoff](../STATUS.md#dmi-034-managed-existing-jj-lifecycle-accepted-2026-10-20). DMI-037 implementation exists and all six final parent checks pass, but it remains In progress and unaccepted after final independent round-3 report-only CHANGES_REQUIRED review. The source-epoch predicate rejects a valid exact Stop proof on an ancestral proposal after a fresh fork; see the [current handoff](../STATUS.md#dmi-037-final-review-report-only-2026-10-20). DMI-038/039 and DMI-042 remain Planned. Preserve foreground capacity; advisors count toward worker/fan-out limits. Separate jj workspaces require an existing jj repository and are not OS isolation. Do not mutate shared history concurrently or initialize repositories automatically.

## Next-session handoff

1. Run a separate bounded DMI-037 repair for exact-proven stopped ancestral proposals relative to a fresh foreground, without requiring the abandoned source agent's epoch to advance. Add the Runtime/public-API fork-before-second-cancellation-notice regression, preserve original results and complete pairs, and prove exactly one fresh provider turn with no fake ToolResult or old-work replay. Then obtain fresh review and full validation; DMI-037 remains unaccepted until then.
2. DMI-034's managed existing-jj lifecycle is Done within its bounded scope; the earlier execution-directory seam acceptance and full lifecycle evidence remain separately recorded. DMI-032/033/035/036 are Done within bounded contracts after fresh exact-CLEAN review and parent validation; their five previous findings and CHANGES_REQUIRED verdicts remain historical, resolved evidence. Do not rewrite their prior verdicts.
3. DMI-040 remains Done within its bounded scope; its macOS resource backend remains fail-closed and unvalidated on macOS. Keep DMI-038 dependent on completion/review of DMI-037; DMI-039 and DMI-042 remain Planned. DMI-015 remains the integrated acceptance gate and must validate the full deterministic offline workflow after its dependencies land.
4. Use Rust 1.96.1 workspace validation, independent Rust 1.89 core tests, disposable fixtures and the retained Wasmtime suite where affected. Never run live providers, inspect credentials or operate on a real user workspace without explicit authorization. Validate same-version restart/recovery correctness; do not add legacy migration or compatibility gates.
5. Keep roadmap and STATUS aligned with observed implementation evidence. The former DMI-015 key remediation/manual smoke is historical, not the next action. Do not advance Self-host or claim MVP completion until the redesigned acceptance passes.
