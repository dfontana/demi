# Demi implementation tickets

This index separates the current acceptance gate, future planned work, and archived bounded component acceptances. Ticket status is authoritative in each ticket. Start with [STATUS.md](../../STATUS.md), then the selected ticket and design references. [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) defines the accepted replacement product contract; component completion does not imply integrated MVP acceptance.

## Active — In progress

| Ticket | Work | Status |
|---|---|---|
| [DMI-015](DMI-015-mvp-coding-workflow.md) | Integrated deterministic ADR-0005 coding workflow and MVP acceptance gate | In progress — ready for formal acceptance-test authoring/execution; not yet run or accepted |

All DMI-031–042 component tickets are Done within their bounded contracts and archived below. The four-feature source batch passed final Linux validation. Its three-round consolidated review history remains accurate: round 3 was report-only **CHANGES_REQUIRED** for one LOW activity-label finding; all findings are closed, with the LOW closure receiving a separate narrow exact-CLEAN verification. This did not make the broad round-3 verdict CLEAN or constitute a fourth broad review. See [current evidence and limitations](../../STATUS.md#current-acceptance-and-validation). DMI-015 is the next task; no old missing-key/manual-provider authorization or removed legacy CLI fixture is a prerequisite.

## Active — Planned Phase 1 redesign

No DMI-031–042 implementation ticket remains planned. The only remaining Phase 1 work is the integrated DMI-015 acceptance gate above.

## Active — Planned Self-host and extensibility

All **15** tickets DMI-016–030 remain Planned, gated on DMI-015 acceptance:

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

DMI-001–014 preserve their original historical acceptance. DMI-031–042 are accepted within their explicit ADR-0005 component contracts. All **26 Done** tickets are archived here; none accepts DMI-015 or marks the integrated MVP complete.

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
- [DMI-013 — On-demand skills and prompts](done/DMI-013-on-demand-skills.md)
- [DMI-014 — Client command/event API](done/DMI-014-client-command-event-api.md)
- [DMI-031 — Native tool trust policy](done/DMI-031-native-tool-trust-policy.md)
- [DMI-032 — Emissary delegation and advisors](done/DMI-032-emissary-delegation-and-advisors.md)
- [DMI-033 — Model pool and session defaults](done/DMI-033-model-pool-and-session-defaults.md)
- [DMI-034 — Managed jj workspace lifecycle](done/DMI-034-jj-workspace-coordination.md)
- [DMI-035 — Native file tools](done/DMI-035-native-file-tools.md)
- [DMI-036 — Unix shell and output artifacts](done/DMI-036-unix-shell-and-output-artifacts.md)
- [DMI-037 — Branch-aware conversation tree](done/DMI-037-conversation-tree.md)
- [DMI-038 — Automatic context compaction](done/DMI-038-automatic-context-compaction.md)
- [DMI-039 — Paused-session recovery UI](done/DMI-039-interruption-recovery-ui.md)
- [DMI-040 — Lazy skills and prompts](done/DMI-040-lazy-skills-and-prompts.md)
- [DMI-041 — Slash-command discovery](done/DMI-041-slash-command-discovery.md)
- [DMI-042 — TUI-first CLI retirement](done/DMI-042-tui-first-cli-retirement.md)

## Dependency summary

```text
031,033 -> 032
031 -> 035,036
031,032,036 -> 034
032 -> 037,040
033,037 -> 038
007,014,031,032,035,036 -> 039
014 -> 041
031-041 -> 042
031-042 -> 015
015 -> 016; 015,016 -> 017 -> 018
018 -> 019 -> later extension tickets
018,028,029 -> 030
```

The dependency graph is acyclic. DMI-015 is the integrated gate—not a component dependency for DMI-031–042—and no work beyond DMI-015 is authorized as the next action. Use the Linux-only validation evidence and preserve fail-closed behavior where macOS capability support has not been validated. No live provider, credential inspection, external network, real user data, or legacy migration is required.
