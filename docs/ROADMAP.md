# Demi roadmap and work index

Read [STATUS.md](../STATUS.md), then the selected ticket and its design references. [ADR-0005](decisions/0005-low-friction-tui-and-native-execution.md) is the accepted replacement product contract; [architecture](ARCHITECTURE.md) and [security](SECURITY.md) distinguish that target from shipped behavior. [BOOTSTRAP-CONTRACT.md](BOOTSTRAP-CONTRACT.md) and [LEGACY-CLI.md](LEGACY-CLI.md) remain current-code references, not requirements to preserve obsolete administration UX.

**This revision changes planning/documentation and removes a redundant experiment, not runtime behavior.** The native trust policy, emissary, useful shell/file tools, tree, paused reopen, and automatic compaction are not yet implemented. Phase 1 remains open. No new live provider or credential authorization is implied.

**Host scope: Linux and macOS only. Windows is out of scope.** Current native filesystem/Process validation is Linux-only; existing macOS gaps remain fail-closed until their replacement adapters are implemented and tested. Core MSRV remains Rust 1.89; application/adapters and the retained Wasmtime workspace are validated on 1.96.1.

## Current state — Foundation validated

- **DMI-001–014: Done and [archived](tickets/done/README.md)** for their original bounded scopes. Durable SQLite intent/results, in-process scheduling, provider plumbing, tool-call pairing, native read/edit/Process experiments, explicit summaries/resources, and local Client APIs are delivered foundations—not the redesigned MVP.
- **DMI-015: In progress.** Its prior five-test offline workflow gate remains historical evidence. The ticket now validates the ADR-0005 vertical after DMI-031–042; the old missing-key/manual approval workflow is held, not the next action.
- **DMI-031–042: Planned.** These are the bounded implementation path, with design contracts and deterministic offline acceptance before redesigned live acceptance.
- **DMI-016–030: Planned.** Their contracts/dependencies have been reconciled with the new native policy; alternative clients, self-hosting and production extensions remain later work.
- Rig's standalone source, lockfile and CI lane are retired after comparison with production provider fixtures; [findings](research/rig-spike.md) remain historical. The [Wasmtime proof](research/wasmtime-spike.md) and its CI lane remain because no production component host supersedes them.

See the [ticket index](tickets/README.md) for the complete active/archive split and the [last runtime acceptance](../STATUS.md#process-product-and-offline-mvp-acceptance) for scoped evidence. Prior test totals do not prove the redesign.

## Milestones and ordering

### 0. Foundation — scripted durable core and responsive TUI (complete)

Original DMI-001–003 delivered a reproducible scripted kernel/TUI and crash/control validation. DMI-004–014 extended that foundation within explicitly bounded contracts. Their Done status is preserved; replacement work is tracked separately rather than rewriting completed acceptance.

**Archive:** [DMI-001–014](tickets/done/README.md). Historical native permissions, approval dispatch and operator closure are current implementation details to migrate safely, not the intended user interaction.

### 1. MVP — low-friction TUI coding agent (in progress)

The foreground emissary stays conversationally available while in-process workers perform substantive tasks. Ordinary native work uses the OS user's authority without per-action approvals; the default emissary's restricted palette is a role boundary, not a sandbox. Direct-work mode and model/worker-limit overrides are session-only. Preserve durable intent, honest uncertainty, ordering and fencing while replacing operator rituals.

| Ticket | Bounded work | Status |
|---|---|---|
| [DMI-031](tickets/DMI-031-native-tool-trust-policy.md) | Native trust/role policy and safe legacy transition | Planned |
| [DMI-033](tickets/DMI-033-model-pool-and-session-defaults.md) | Eligible models, explicit default/cheap presets and TUI overrides | Planned |
| [DMI-032](tickets/DMI-032-emissary-delegation-and-advisors.md) | Available foreground, worker reuse, full-tool advisors and admission limits | Planned |
| [DMI-035](tickets/DMI-035-native-file-tools.md) | Useful ordinary-authority read/create/edit/search tools | Planned |
| [DMI-036](tickets/DMI-036-unix-shell-and-output-artifacts.md) | Unix shell, inherited environment, optional deadline and uncapped ephemeral logs | Planned |
| [DMI-034](tickets/DMI-034-jj-workspace-coordination.md) | Delegated jj-only workspace ownership/integration | Planned |
| [DMI-037](tickets/DMI-037-conversation-tree.md) | Branch navigation and execution-activation fencing | Planned |
| [DMI-038](tickets/DMI-038-automatic-context-compaction.md) | Automatic source-bound compaction and `/compact` | Planned |
| [DMI-039](tickets/DMI-039-interruption-recovery-ui.md) | Paused reopen; Retry, Stop or agent-led investigation | Planned |
| [DMI-040](tickets/DMI-040-lazy-skills-and-prompts.md) | Automatic text discovery, lazy skill bodies and editor templates | Planned |
| [DMI-041](tickets/DMI-041-slash-command-discovery.md) | Contextual slash picker with insert-before-execute behavior | Planned |
| [DMI-042](tickets/DMI-042-tui-first-cli-retirement.md) | Retire public administration only after TUI replacements work | Planned |
| [DMI-015](tickets/DMI-015-mvp-coding-workflow.md) | Integrated redesigned coding/delegation/recovery acceptance | In progress — implementation dependencies open |

**MVP exit:** deterministic TUI/runtime fixtures prove the integrated inspect → delegate/edit → shell/test → report workflow, conversational foreground availability, limits, branches, compaction and interruption recovery. No native grant/approval/dispatch/ledger-ID/call-repair rituals in normal use. Preserve old uncertainty when retrying as a new attempt. Run any later live acceptance only with fresh bounded authorization and disposable data; no live/key gate is authorized by this cleanup. See DMI-015 for the actual gate.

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

DMI-031 and DMI-033 can start now; DMI-041 can proceed independently. Tooling and orchestration may be split across disjoint ownership after shared contracts settle. Preserve foreground capacity; advisors count toward worker/fan-out limits. Separate jj workspaces require an existing jj repository and are not OS isolation. Do not mutate shared history concurrently or initialize repositories automatically.

## Next-session handoff

1. Read [STATUS](../STATUS.md), [ADR-0005](decisions/0005-low-friction-tui-and-native-execution.md), [DMI-031](tickets/DMI-031-native-tool-trust-policy.md) and its architecture/security references. Start with a bounded native policy/role/migration design and implementation slice, including deterministic migration tests proving pending legacy approvals/interrupted work never execute automatically.
2. DMI-033/model configuration and DMI-041/slash discovery are independent parallel candidates. Do not implement the whole redesign in one revision.
3. Use Rust 1.96.1 workspace validation, independent Rust 1.89 core tests, disposable fixtures and the retained Wasmtime suite where affected. Never run live providers, inspect credentials or operate on a real user workspace without explicit authorization.
4. Update tickets, this roadmap and STATUS together after observed evidence. The former DMI-015 key remediation/manual smoke is held history, not the next action. Do not advance Self-host or claim MVP completion until the redesigned acceptance passes.
