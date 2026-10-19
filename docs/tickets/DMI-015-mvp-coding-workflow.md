# DMI-015 — MVP coding workflow and redesign acceptance gate

- **Phase / priority:** 1 MVP exit gate / P0
- **Status:** In progress — the prior deterministic offline workflow gate is accepted for its original scripted/permission-gated behavior and remains historical evidence, not ADR-0005 acceptance. DMI-031's native role/policy core, DMI-040's lazy resource discovery/editor integration, and DMI-041's contextual picker are Done for their bounded contracts; the integrated vertical and DMI-015 acceptance remain open. DMI-032/033 model routing and limit controls are implemented, but their final round-3 report-only review remains CHANGES_REQUIRED with two findings after two fix rounds; DMI-035/036 remain unaccepted after a final CHANGES_REQUIRED adapter report with three findings. See the [current review handoff](../../STATUS.md#current-unresolved-reviews-and-parent-validation-2026-10-19). The old missing-key manual-provider gate is not the next action, and its dated authorization does not authorize a live smoke of the redesigned workflow.
- **Depends on:** [DMI-031](done/DMI-031-native-tool-trust-policy.md), [DMI-032](DMI-032-emissary-delegation-and-advisors.md), [DMI-033](DMI-033-model-pool-and-session-defaults.md), [DMI-034](DMI-034-jj-workspace-coordination.md), [DMI-035](DMI-035-native-file-tools.md), [DMI-036](DMI-036-unix-shell-and-output-artifacts.md), [DMI-037](DMI-037-conversation-tree.md), [DMI-038](DMI-038-automatic-context-compaction.md), [DMI-039](DMI-039-interruption-recovery-ui.md), [DMI-040](done/DMI-040-lazy-skills-and-prompts.md), [DMI-041](done/DMI-041-slash-command-discovery.md), [DMI-042](DMI-042-tui-first-cli-retirement.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Deliver and validate one reproducible, TUI-first coding workflow under ADR-0005: converse with a responsive foreground emissary; delegate a bounded task to an in-process worker; inspect and change a disposable workspace with native file tools; run an ordinary Unix-shell test; coordinate any jj workspace work through workers; receive ordered child results; and report the exact observed outcomes. Exercise the new model defaults, skills/prompts, branch/context behavior, and interruption choices where they form part of the integrated flow. Verify normal native authority is described honestly as ambient OS-user access, not a sandbox. Use the TUI-first product surface; no compatibility guarantee for superseded CLI entry points is required.

## Current implementation handoff

- The current TUI opens paused. Opening alone does not schedule Ready agents; user input or `/resume` activates the visible conversation. `/direct` is a session-only role change for subsequent turns. Ordinary native inspection is available by default; direct mode enables ordinary native work tools. The scripted provider does not propose tools.
- `/code`, `/fanout`, and `/spawn` and the old TUI `--read-workspace`, `--write-workspace`, and `--process-*` options are retired. Legacy owner CLI workflows remain until DMI-042; their continued presence does not make them compatibility requirements for the replacement.
- DMI-031's host-owned native role/policy core and DMI-041's contextual picker/TUI integration are accepted Done within bounded contracts. DMI-040's conventional lazy text-resource discovery/editor integration is also Done within its bounded scope; it does not accept the integrated vertical. DMI-035/036 remain In progress and unaccepted after a final report-only adapter review returned CHANGES_REQUIRED following two fix rounds; three unresolved findings are recorded in the [current review/validation handoff](../../STATUS.md#current-unresolved-reviews-and-parent-validation-2026-10-19).
- DMI-032/033 orchestration, model routing, and session limit controls are implemented, but their final round-3 report-only review remains CHANGES_REQUIRED with two findings after two fix rounds. Earlier exact product-pin routing and notification/context-budget fixes remain fixed. The initial review launch hit a usage limit; the user's explicit retry completed the review. The current parent validation does not close the findings.
- Parent validation passes **649 workspace tests / 17 ignored** and **273 independent core MSRV tests**, plus Rust 1.96.1 fmt, strict Clippy, build, and Unix PTY smoke. These checks do not clear review findings or accept DMI-015. The integrated ADR-0005 workflow remains unaccepted; do not promote other tickets based on test totals alone.

## Acceptance

- A deterministic offline end-to-end test composes the redesigned delegation-first flow in a temporary database and disposable directory/jj repository. It does not rely on credentials, network, a live provider, or the user's checkout.
- The emissary remains available while a child runs; worker identity, assignment, model, provenance, input targeting, result ordering, and stale-result fencing survive the tested restart/race boundaries.
- A worker can read/create/update nested fixture files, execute a bounded test command in its assigned cwd, and return accurate exit/timeout/cancel and bounded output-artifact results without per-operation approvals. Tests prove this is ordinary OS-user authority, not confinement.
- Model pool/default/cheap selection, automatic text-skill/prompt discovery, contextual slash discovery, conversation-branch activation, and branch-relative context are exercised with deterministic fixtures where applicable; abandoned branch context/effects/files are not silently restored or replayed.
- Reopen restores work paused. The test covers explicit continuation and at least one uncertain-operation choice, proving Retry creates a linked attempt without erasing old uncertainty and Stop/agent-directed recovery do not claim rollback.
- The TUI-first product exposes the redesigned workflow without a requirement to preserve old CLI/API/database/config behavior or convert old schemas. Unsupported older formats may require new disposable state; never automatically delete user files/databases or reinterpret old approvals/grants as new authorization. No legacy migration or compatibility acceptance gate applies.
- Rust/Linux/macOS support claims remain limited to implemented and validated behavior. No MVP/Self-host promotion occurs until this redesigned vertical and its review/validation evidence pass.

## How to test

Add deterministic integration tests with scripted providers, disposable DBs/filesystems/jj repos, synthetic environment variables, and injected crash/output failures. Run the required project validation and review process for the implementation. Do not run live providers, inspect real credentials, contact external networks, or touch the user's workspace/database under this ticket. Any future live-provider smoke requires separate current authorization; the old DMI-015 manual-gate authorization is not transferable.

## Historical evidence retained

- The original offline workflow acceptance, its test composition, and its bounded claims remain documented in the [workflow handoff](../research/mvp-workflow.md). This is historical evidence for the original workflow, not acceptance of the ADR-0005 redesign.
- The old provider/manual-gate authorization and missing-key record remain in that handoff solely as history. They do not create a new live-test action or authorization.
- The independently scoped [Process product evidence](../research/process-product.md), [resource-consumer evidence](../research/resource-consumer.md), and prior [STATUS checkpoint](../../STATUS.md#process-product-and-offline-mvp-acceptance) remain valid for their original bounded behavior; none substitutes for this redesigned vertical.

## Non-goals

This ticket is not a security certification, a live-provider authorization, proof of monetary limits, a sandbox claim, or a replacement for the detailed acceptance tests in DMI-031–042. Do not mark MVP complete from the old offline suite or from a missing-key/manual smoke attempt.
