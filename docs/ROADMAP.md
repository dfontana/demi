# Demi roadmap and work index

Read [STATUS.md](../STATUS.md), then the selected ticket and design references. [ADR-0005](decisions/0005-low-friction-tui-and-native-execution.md) is the accepted replacement-product contract. [Architecture](ARCHITECTURE.md) and [Security](SECURITY.md) distinguish accepted component behavior from the still-open integrated gate.

**Indexed catalog through DMI-043: 43 tickets — 27 Done, 1 In progress, 15 Planned.** DMI-001–014 preserve their original bounded acceptance. DMI-031–043 are Done within their bounded contracts. DMI-015 remains the integrated Phase 1 acceptance gate; its deterministic test is ready but **has not been run or accepted**. DMI-043 is a separately owner-authorized Codex subscription-auth feature, not DMI-015 evidence or a dependency. Concurrent planning drafts are not included in this indexed checkpoint/count. DMI-016–030 remain Planned. Do not claim MVP/Self-host completion.

**Host scope: Linux and macOS only; Windows is out of scope.** The final source batch has Linux validation only. Native macOS capabilities that are not implemented fail closed; managed jj and text-resource discovery have no macOS parity claim. Core MSRV is Rust 1.89; application/adapters are validated on Rust 1.96.1.

## Current state — DMI-015 gate open; DMI-043 Done

- **DMI-031–042: Done and [archived](tickets/done/README.md)** within their bounded component contracts. This includes native authority/orchestration, model routing, managed jj, file/shell tools, conversation tree, automatic/focused compaction, guided recovery, lazy text resources, slash discovery, and public CLI retirement. Their acceptance does not establish the complete vertical.
- **DMI-015: In progress; ready, not run or accepted.** Its cohesive deterministic integrated test has not been authorized or run in this feature handoff. The durable readiness matrix, required evidence, and limits are in [DMI-015](tickets/DMI-015-mvp-coding-workflow.md#dmi-015-readiness-matrix). Keep it separate from DMI-043; do not count old grants/review/dispatch workflows, the retired legacy `mvp_workflow` fixture, component tests, or the six source-validation checks as DMI-015.
- **DMI-043: Done within bounded scope.** All six final Linux checks passed; the results, 150 matching source hashes, preserved review finding/verdict, and bounded limitations are recorded in [DMI-043](tickets/DMI-043-codex-subscription-authentication.md) and [STATUS](../STATUS.md#current-acceptance-and-validation). One independent review returned CHANGES_REQUIRED for MEDIUM R1, fixed in one pass; this is not a CLEAN review, and no second review was run. See [README usage](../README.md#explicit-codex-subscription-usage--dmi-043-in-progress). This is neither a DMI-015 dependency nor integrated-gate evidence.
- **DMI-016–030: Planned.** Alternative frontend, self-hosting, Wasm/WIT components, MCP, packages, and release/performance work remain gated on DMI-015 acceptance.
- **Public launch at the accepted baseline:** `demi [OPTIONS]` starts the default scripted zero-network TUI; no `tui`, `demo`, or legacy administration subcommand is present. DMI-043 does not change the default. See [README](../README.md) and [DMI-042](tickets/done/DMI-042-tui-first-cli-retirement.md). The [legacy guide](LEGACY-CLI.md) is a non-runnable historical archive.
- **Accepted pre-DMI-043 source checkpoint:** `wppxvpssmoxm` / `c26d6b78e8dc`, atop `4ebdef6fb782`, consolidated review base `070a90d14658`. Its six-check evidence, review chronology and remaining limits are in [STATUS](../STATUS.md#current-acceptance-and-validation). This is historical baseline evidence, not DMI-043 validation. The consolidated broad review had three rounds and a final round-3 **CHANGES_REQUIRED** verdict; all findings were fixed, with the final LOW finding closed by a separate narrow CLEAN verification. Do not reclassify round 3 as CLEAN or call the narrow check a fourth broad review.

DMI-037's exact stopped-ancestor projection, DMI-038's retained source-bound maintenance, DMI-039's guided linked recovery/confirmed alternate directory, and DMI-042's CLI retirement are accepted and archived. Details and historical findings remain in [STATUS](../STATUS.md#consolidated-dmi-037-042-acceptance-2026-10-22). No live-provider, credential, real-workspace, external-network, or macOS parity authorization follows from these acceptances.

## Milestones and ordering

### 0. Foundation — complete

DMI-001–003 delivered the scripted durable core and responsive TUI; DMI-004–014 added historical bounded capabilities. Their original Done status and evidence remain valid for those scopes. Replacement implementation is tracked separately rather than rewriting those acceptances.

**Archive:** [DMI-001–014](tickets/done/README.md). Older native permission, approval, and CLI workflows remain historical implementation details, not replacement UX or compatibility requirements.

### 1. MVP — low-friction TUI coding agent (acceptance in progress)

The intended product keeps the foreground conversationally available while in-process workers perform substantive tasks. Normal native work uses the OS user's authority without per-operation approvals; a restricted emissary palette is a role boundary, not a sandbox. Direct mode and model/worker-limit overrides are session-only. Preserve durable intent, honest uncertainty, ordering and fencing. Breaking CLI/API/database/config replacement is preferred over compatibility shims or migrations; unsupported old formats are preserved/rejected, never automatically deleted or treated as new authorization.

| Ticket | Bounded work | Status |
|---|---|---|
| [DMI-031](tickets/done/DMI-031-native-tool-trust-policy.md) | Native trust/role policy core | Done — bounded scope |
| [DMI-032](tickets/done/DMI-032-emissary-delegation-and-advisors.md) | Foreground availability, delegation, advisors, admission limits | Done — bounded scope |
| [DMI-033](tickets/done/DMI-033-model-pool-and-session-defaults.md) | Eligible models, default/cheap presets and session overrides | Done — bounded scope |
| [DMI-034](tickets/done/DMI-034-jj-workspace-coordination.md) | Assigned execution directory and managed existing-jj lifecycle | Done — bounded scope |
| [DMI-035](tickets/done/DMI-035-native-file-tools.md) | Ordinary native file operations | Done — bounded scope |
| [DMI-036](tickets/done/DMI-036-unix-shell-and-output-artifacts.md) | Ordinary Unix shell and bounded result artifacts | Done — bounded scope |
| [DMI-037](tickets/done/DMI-037-conversation-tree.md) | Branch navigation, activation fencing and provenance | Done — bounded scope |
| [DMI-038](tickets/done/DMI-038-automatic-context-compaction.md) | Automatic source-bound compaction and focused `/compact` | Done — bounded scope |
| [DMI-039](tickets/done/DMI-039-interruption-recovery-ui.md) | Paused reopen, Stop/Retry/investigation and guided recovery | Done — bounded scope |
| [DMI-040](tickets/done/DMI-040-lazy-skills-and-prompts.md) | Lazy text discovery and editor integration | Done — bounded scope |
| [DMI-041](tickets/done/DMI-041-slash-command-discovery.md) | Contextual slash picker | Done — bounded scope |
| [DMI-042](tickets/done/DMI-042-tui-first-cli-retirement.md) | TUI-first CLI surface and legacy workflow retirement | Done — bounded scope |
| [DMI-015](tickets/DMI-015-mvp-coding-workflow.md) | Integrated deterministic workflow and acceptance gate | **In progress — ready, not run or authorized** |
| [DMI-043](tickets/DMI-043-codex-subscription-authentication.md) | Separate Codex subscription authentication | **Done — bounded scope; six final Linux checks pass** |

**MVP exit:** DMI-015 must pass a deterministic TUI-first vertical covering inspect → delegate/edit → shell/test → ordered report, plus branch/context, resources and paused recovery as documented in its readiness matrix. Preserve originals/provenance; no blind replay. The test uses disposable fixtures, no credentials/network/live provider or real user data. DMI-043 is a separately authorized provider-auth feature; it does not authorize or satisfy DMI-015 and does not change this gate.

### 2. Self-host — planned after DMI-015

| Ticket | Work | Status |
|---|---|---|
| [DMI-016](tickets/DMI-016-alternative-frontend.md) | Independent local frontend/API consumer | Planned |
| [DMI-017](tickets/DMI-017-self-host-dogfood.md) | Bounded Demi-on-Demi task, steering and recovery | Planned |
| [DMI-018](tickets/DMI-018-runtime-install-performance-baseline.md) | Install, backup/restore and measured runtime baseline | Planned |

### 3. Full — replaceable semantic frontend and portable extensions (planned)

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
| [DMI-027](tickets/DMI-027-mcp-capability.md) | Separately configured/enabled MCP registry/tools | Planned |
| [DMI-028](tickets/DMI-028-marketplace-packages-trust.md) | Packages, provenance and trust | Planned |
| [DMI-029](tickets/DMI-029-extension-parity-security-suite.md) | Full-view parity and cross-boundary security | Planned |
| [DMI-030](tickets/DMI-030-release-performance-install.md) | Packaging, dependencies and measured performance | Planned |

Future Wasmtime/WIT guests retain no ambient authority, versioned contracts and per-call grant checks. Native OS-user authority does not authorize plugins, packages, MCP startup or untrusted RPC. UI guests return semantic views/actions, not terminal escapes; keep native fallbacks and a provider/framework-neutral core.

## Dependency graph

Ticket-level dependency lists are authoritative; the full graph is acyclic. Completed dependencies are omitted below.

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
005,033,042 -> 043
015 -> 016; 015,016 -> 017 -> 018
018 -> 019 -> later extension tickets
018,028,029 -> 030
```

All DMI-031–042 dependencies are Done within bounded scopes; DMI-015 is the integrated gate, not a component dependency. DMI-043 separately depends on accepted DMI-005, DMI-033 and DMI-042; it is not a DMI-015 prerequisite or acceptance substitute. Preserve foreground capacity, exact task/run provenance, original uncertain observations, same-version paused reopen and no blind replay. Existing-jj coordination is not OS isolation. Do not mutate shared history concurrently or initialize repositories automatically.
