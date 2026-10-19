# DMI-015 — MVP coding workflow and redesign acceptance gate

- **Phase / priority:** 1 MVP exit gate / P0
- **Status:** In progress — the prior deterministic offline workflow gate is accepted for its original scripted/permission-gated behavior and remains historical evidence, not ADR-0005 acceptance. Current partial implementation includes native policy/file/shell tools, model-pool configuration, and the slash picker; the integrated vertical, parent review/validation, and required acceptance tests remain open. DMI-040 implementation has started but is not yet delivered. No redesign ticket is Done. The old missing-key manual-provider gate is not the next action, and its dated authorization does not authorize a live smoke of the redesigned workflow.
- **Depends on:** [DMI-031](DMI-031-native-tool-trust-policy.md), [DMI-032](DMI-032-emissary-delegation-and-advisors.md), [DMI-033](DMI-033-model-pool-and-session-defaults.md), [DMI-034](DMI-034-jj-workspace-coordination.md), [DMI-035](DMI-035-native-file-tools.md), [DMI-036](DMI-036-unix-shell-and-output-artifacts.md), [DMI-037](DMI-037-conversation-tree.md), [DMI-038](DMI-038-automatic-context-compaction.md), [DMI-039](DMI-039-interruption-recovery-ui.md), [DMI-040](DMI-040-lazy-skills-and-prompts.md), [DMI-041](DMI-041-slash-command-discovery.md), [DMI-042](DMI-042-tui-first-cli-retirement.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Deliver and validate one reproducible, TUI-first coding workflow under ADR-0005: converse with a responsive foreground emissary; delegate a bounded task to an in-process worker; inspect and change a disposable workspace with native file tools; run an ordinary Unix-shell test; coordinate any jj workspace work through workers; receive ordered child results; and report the exact observed outcomes. Exercise the new model defaults, skills/prompts, branch/context behavior, and interruption choices where they form part of the integrated flow. Verify normal native authority is described honestly as ambient OS-user access, not a sandbox. Use the TUI-first product surface; no compatibility guarantee for superseded CLI entry points is required.

## Current implementation handoff

- The current TUI opens paused. Opening alone does not schedule Ready agents; user input or `/resume` activates the visible conversation. `/direct` is a session-only role change for subsequent turns. Ordinary native inspection is available by default; direct mode enables ordinary native work tools. The scripted provider does not propose tools.
- `/code`, `/fanout`, and `/spawn` and the old TUI `--read-workspace`, `--write-workspace`, and `--process-*` options are retired. Legacy owner CLI workflows remain until DMI-042; their continued presence does not make them compatibility requirements for the replacement.
- DMI-031/035/036 implementation is present but parent acceptance is pending. Core review fixes were reported with 254 tests; this is not a parent-observed full-workspace check. Native-adapter review fixes remain pending: R1 FIFO handling, R2 permissions, and R3 file-descriptor fallback.
- DMI-033's eligible pool/default-cheap preset configuration is implemented, but per-assignment TUI model routing/orchestration is not wired. DMI-041's picker is implemented but remains In progress pending parent acceptance. DMI-040 has started; no delivered implementation is claimed.
- No current parent full-workspace validation or integrated DMI-015 acceptance is claimed here. Keep all redesigned tickets In progress/Planned as indexed; do not promote any to Done before review and validation.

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
