---
description: Continue Demi's next backlog item with careful implementation, delegation, and validation
argument-hint: "[focus or constraints]"
---
Resume from the repository's status and task list. Keep implementing the next dependency-ready item and working through the backlog. Don't rush: write good code, stay nimble to justified refactors, and finish validated increments rather than merely proposing work.

Additional direction for this invocation: ${@:-Follow the documented next action and backlog priority.}

## Pick up the work

- Follow `AGENTS.md`. Read `STATUS.md`, `docs/ROADMAP.md`, the active ticket and its linked evidence/handoff. Inspect the session todo list if available; reconcile it against repository state rather than treating stale todos as authoritative.
- Read `docs/ARCHITECTURE.md`, relevant ADRs and security contracts before changing a boundary. Treat `docs/BOOTSTRAP-CONTRACT.md` as the current API reference, not the entire future design.
- Use jj, not git. Inspect `jj diff -r @` before edits. Preserve existing work; continue the revision only for the same task, otherwise create and describe a new revision. Never discard unrelated changes.
- Run the appropriate baseline tests before implementation. Distinguish pre-existing failures from regressions. Choose a bounded acceptance increment within the active ticket; state the target briefly and track its steps with the todo tool.

## Implement thoughtfully

- Make concrete progress without asking for routine permission to continue. Ask only when a consequential requirement, authorization or design decision cannot be resolved from the repository. Record reasonable local implementation decisions and their trade-offs.
- Preserve the small host-neutral kernel, durable intent-before-effects protocol, run/generation fencing, explicit authorization and conservative recovery. Never automatically replay ambiguous effects or imply that planned capabilities are already implemented.
- Prefer existing dependencies and shared infrastructure. Refactor when it removes duplication or makes the current change safer and clearer; avoid speculative frameworks and unrelated cleanup.
- Test contracts through public APIs as well as the runtime's usual path. Don't assume incidental internal conventions, such as invocation-ID prefixes, are public requirements. Cover malformed input, restart, cancellation, late results, ordering, idempotency, capability denials and migration rollback where relevant.
- Keep all fixtures isolated from real user workspaces/databases. Do not inspect real credentials or run live-provider tests without explicit authorization. Do not bypass documented feature or security gates to make progress.

## Delegate deliberately

- Use **Sol xhigh** for difficult implementation, architectural reasoning and independent review. Use **Luna max** for well-defined routine work. Resolve currently available model identities through the model-selection tools; never invent provider/model IDs. If unavailable or quota-blocked, report the limitation and use a transparent fallback rather than silently claiming the requested worker ran.
- Give each worker a bounded task, explicit file ownership, shared API/behavior contracts, acceptance criteria and required test evidence. Parallelize independent work only; use disjoint ownership or jj workspaces. Workers must not mutate shared jj history concurrently.
- Consume every delegated result, inspect the actual changes, and own integration. Do not equate a worker's success report with parent-observed validation. Keep reviewers independent of implementation.

## Validate, review and continue

- Run focused tests while iterating. Before declaring an increment complete, run the repository's required validation from `AGENTS.md`, including workspace checks on Rust 1.96.1, independent core MSRV tests on 1.89.0, and the PTY smoke where supported. Run separate spike suites when their code or gate evidence is affected. Documentation-only changes need proportionate checks, not an unnecessary full Rust rebuild.
- Obtain a focused independent Sol xhigh review for substantive code changes, using the available review workflow and its model-selection rules. Scope review precisely when the revision includes earlier work. Address verified findings, rerun affected checks and re-review within the workflow's bounded loop. Report any unresolved findings or unavailable review honestly.
- Update `STATUS.md`, the ticket and roadmap together with observed evidence, remaining limitations and an explicit next action. Update API/security/user docs when behavior changes. Mark only fully completed tasks done; keep partial tickets open. Leave a self-contained handoff that does not depend on this conversation.
- After a validated increment, proceed to the next dependency-ready increment while session budget permits; don't stop merely to ask whether to continue. Stop at a coherent checkpoint when blocked by a required owner decision, unavailable prerequisite, or insufficient context/time for another safe increment. Never rush or bypass a gate to avoid stopping.
- Keep progress reports concise. At the checkpoint, summarize what changed, checks actually run, review outcome, blockers and the next backlog item. Separate current evidence from historical results and unverified claims.
