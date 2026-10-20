# Demi implementation tickets

This index separates current implementation work from archived, completed tickets. Ticket status is authoritative in each ticket: mark work In progress when implementation begins, and mark Done only after observed implementation and validation evidence. Start with [STATUS.md](../../STATUS.md), then select a dependency-ready item. [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) defines the accepted target contract; the current partial implementation and acceptance state are recorded in STATUS, not implied by the design.

## Active — In progress

| Ticket | Work | Status |
|---|---|---|
| [DMI-015](DMI-015-mvp-coding-workflow.md) | Rebased MVP gate: deliver and test the ADR-0005 vertical workflow | In progress |
| [DMI-037](DMI-037-conversation-tree.md) | Branch-aware conversation tree | In progress — implemented and validated, but unaccepted after final round-3 report-only CHANGES_REQUIRED (one MEDIUM finding) |

DMI-031–036, DMI-040, and DMI-041 are Done within bounded contracts and archived below; none accepts the integrated ADR-0005 vertical. Fresh independent Sol xhigh review returned exact CLEAN for DMI-032/033/035/036 after two test-only fix rounds; all five findings from the previous report-only endpoint are resolved, with their verdict/history retained. Parent validation for those components passed 655 workspace tests (17 ignored) and 274 core MSRV tests plus fmt, strict Clippy, build, and Unix PTY smoke. See the [native acceptance handoff](../../STATUS.md#bounded-native-repair-acceptance-2026-10-19). DMI-034 is Done within its bounded contract: its execution-directory seam and managed existing-jj lifecycle have separate evidence; fresh managed-slice round-2 review was exact CLEAN and parent validation passed 685 workspace tests (17 ignored) and 287 core MSRV tests plus the remaining checks. Its two round-1 findings remain preserved as historical, resolved review evidence. See the [full DMI-034 handoff](../../STATUS.md#dmi-034-managed-existing-jj-lifecycle-accepted-2026-10-20). DMI-037 implementation and final validation exist, but it remains In progress and unaccepted after final independent round-3 report-only CHANGES_REQUIRED review; see the [current DMI-037 handoff](../../STATUS.md#dmi-037-final-review-report-only-2026-10-20). The previously accepted offline workflow and DMI-013 resource-consumer evidence remains historical for its original implementation. The old missing-key manual-provider gate is not the next action and does not authorize live testing of the redesigned workflow. DMI-015 requires a new deterministic end-to-end vertical test after its dependencies land; any later live-provider smoke requires separate, current authorization.

## Active — Planned Phase 1 redesign

| Ticket | Work | Status |
|---|---|---|
| [DMI-038](DMI-038-automatic-context-compaction.md) | Automatic branch-relative compaction | Planned |
| [DMI-039](DMI-039-interruption-recovery-ui.md) | Paused-session interruption/recovery UI | Planned |
| [DMI-042](DMI-042-tui-first-cli-retirement.md) | TUI-first CLI and legacy workflow retirement | Planned |

DMI-031–036, DMI-040, and DMI-041 are Done within bounded scopes. Fresh Sol xhigh review returned exact CLEAN for DMI-032/033/035/036; all five previous findings are resolved, and their prior CHANGES_REQUIRED verdicts remain historical. See the [current acceptance handoff](../../STATUS.md#bounded-native-repair-acceptance-2026-10-19) for evidence and limitations. DMI-034 is Done within bounded scope; its execution-directory seam and managed lifecycle evidence remain separate. See the [full DMI-034 acceptance](../../STATUS.md#dmi-034-managed-existing-jj-lifecycle-accepted-2026-10-20). DMI-037 is In progress, implemented and validated but not accepted after final round-3 report-only CHANGES_REQUIRED review; its exact ancestral stopped-proposal finding and next action are in the [current repair handoff](../../STATUS.md#dmi-037-final-review-report-only-2026-10-20). DMI-038/039 and DMI-042 remain Planned. DMI-015 depends on all DMI-031–042 and is the integration/acceptance gate, not a prerequisite for their implementation. Current totals: 42 tickets — 22 Done, 2 In progress, 18 Planned. The dependency summary is:

```text
031 -> 032
031,032,036 -> 034
031 -> 035,036
033 -> 032,038
032 -> 037 -> 038
007,014,031,032,035,036 -> 039
013,032 -> 040
014 -> 041
031-041 -> 042
031-042 -> 015
015,016 -> 017 -> 018
```

The completed foundation tickets are implementation prerequisites already present as the archived records below; the direct dependencies in each active ticket are authoritative. Use jj for repository operations and do not mutate shared history as part of ticket documentation work.

## Active — Planned Self-host and extensibility

| Ticket | Work | Status |
|---|---|---|
| [DMI-016](DMI-016-alternative-frontend.md) | Local alternative frontend/API consumer | Planned |
| [DMI-017](DMI-017-self-host-dogfood.md) | Self-host dogfood loop and operator controls | Planned |
| [DMI-018](DMI-018-runtime-install-performance-baseline.md) | Install, backup/restore and measured runtime baseline | Planned |
| [DMI-019](DMI-019-versioned-wit-tool-host.md) | Versioned WIT tool host and authoring kit | Planned |
| [DMI-020](DMI-020-wasm-provider-world.md) | Wasm provider streaming world | Planned |
| [DMI-021](DMI-021-host-neutral-ui-contract.md) | Host-neutral semantic UI contract | Planned |
| [DMI-022](DMI-022-wasm-input-adapter.md) | Wasm input/editor adapter | Planned |
| [DMI-023](DMI-023-wasm-renderer.md) | Wasm semantic application view/renderers | Planned |
| [DMI-024](DMI-024-wasm-skill-resources.md) | Wasm skill/resource provider | Planned |
| [DMI-025](DMI-025-todo-capability.md) | Durable Todo/task capability | Planned |
| [DMI-026](DMI-026-helix-editor.md) | Helix-style modal editor component | Planned |
| [DMI-027](DMI-027-mcp-capability.md) | Permissioned MCP registry/tools | Planned |
| [DMI-028](DMI-028-marketplace-packages-trust.md) | Marketplace/packages/trust lifecycle | Planned |
| [DMI-029](DMI-029-extension-parity-security-suite.md) | Extension parity and cross-boundary security suite | Planned |
| [DMI-030](DMI-030-release-performance-install.md) | Release packaging and performance/install gate | Planned |

## Archive — Done within bounded scopes

DMI-001–014 preserve their original historical acceptance; DMI-031–036, DMI-040, and DMI-041 are accepted for their explicit ADR-0005 component contracts. All 22 Done tickets are archived in [`done/`](done/README.md). No archive entry implies completion of the integrated MVP or DMI-015.

- [DMI-001 — Scripted durable kernel](done/DMI-001-scripted-durable-kernel.md)
- [DMI-002 — Scripted Ratatui control](done/DMI-002-scripted-ratatui-control.md)
- [DMI-003 — Foundation validation](done/DMI-003-foundation-validation.md)
- [DMI-004 — Wasmtime read-only spike](done/DMI-004-wasmtime-readonly-spike.md)
- [DMI-005 — Rig low-level spike](done/DMI-005-rig-low-level-spike.md)
- [DMI-006 — Verified streaming provider](done/DMI-006-verified-streaming-provider.md)
- [DMI-007 — Effect ledger crash matrix](done/DMI-007-effect-ledger-crash-matrix.md)
- [DMI-008 — Safe read tools](done/DMI-008-safe-read-tools.md)
- [DMI-009 — Workspace path confinement](done/DMI-009-workspace-path-confinement.md)
- [DMI-010 — Approved Write and Process tools](done/DMI-010-approved-write-and-process-tools.md)
- [DMI-011 — Bounded scheduler/mail ACL](done/DMI-011-bounded-scheduler-mail-acl.md)
- [DMI-012 — Context/search/compaction](done/DMI-012-context-search-compaction.md)
- [DMI-013 — On-demand skills](done/DMI-013-on-demand-skills.md)
- [DMI-014 — Client command/event API](done/DMI-014-client-command-event-api.md)
- [DMI-031 — Native tool trust policy (bounded core role/policy)](done/DMI-031-native-tool-trust-policy.md)
- [DMI-032 — Foreground emissary, delegation, advisors, and worker limits](done/DMI-032-emissary-delegation-and-advisors.md)
- [DMI-033 — Eligible model pool and session defaults](done/DMI-033-model-pool-and-session-defaults.md)
- [DMI-034 — jj workspace coordination for delegated work](done/DMI-034-jj-workspace-coordination.md)
- [DMI-035 — Useful native file tools](done/DMI-035-native-file-tools.md)
- [DMI-036 — Ordinary Unix shell and ephemeral output artifacts](done/DMI-036-unix-shell-and-output-artifacts.md)
- [DMI-040 — Automatic lazy skills/prompts and editor integration](done/DMI-040-lazy-skills-and-prompts.md)
- [DMI-041 — Contextual slash-command discovery (picker/TUI integration)](done/DMI-041-slash-command-discovery.md)
