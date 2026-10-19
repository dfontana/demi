# ADR-0005: A conversation-first TUI with delegated work and ordinary native authority

- **Status:** Accepted direction, 2026-10-18; implementation is tracked by DMI-031–042 and the rebaselined DMI-015 gate.
- **Authority:** Owner decisions from the CLI/product scoping session, including explicit authorization to record decisions, revise planning, archive completed tickets, and retire excess spike material.
- **Related:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md), [roadmap](../ROADMAP.md), [ticket index](../tickets/README.md).

## Scope and precedence

The existing command catalog exposes implementation boundaries rather than a usable coding conversation. This decision replaces that product direction; it is not a claim that the replacement is implemented.

### Superseding MVP compatibility direction — 2026-10-19

The owner accepts breaking replacement for the MVP. Do not preserve old CLI/API/database/config behavior or build compatibility shims, migration paths, or old-schema conversion gates. Unsupported old database/config formats may require new disposable state; never automatically delete user files/databases or reinterpret old approvals/grants as new authorization. This supersedes any contrary migration/compatibility language in this ADR and its implementation tickets. It does not relax same-version durability: persist intent and observed outcomes with provenance and generation fences, reopen paused, preserve uncertainty across linked Retry, and never blindly replay ambiguous effects. This planning directive alone does not claim runtime behavior changed.

For the **target native coding workflow**, this ADR supersedes the separate per-agent Read/Write/Process grant and workspace-registration policy, mandatory per-operation approvals and three Process acknowledgments, standalone review/dispatch, manual call-pair closure, and mandatory operator-evidence reconciliation. It also supersedes slash-driven coding/fan-out/spawn, a foreground parent blocked waiting for its workers, explicit-only native resource consumption, and manual-only compaction. The native-policy and recovery portions of ADR-0002 and the native-tool prerequisites in historical research must be read subject to this decision.

The present code still implements those legacy contracts until the replacement tickets land. [BOOTSTRAP-CONTRACT.md](../BOOTSTRAP-CONTRACT.md) and [LEGACY-CLI.md](../LEGACY-CLI.md) remain implementation references, not the target UX. Historical acceptance evidence and completed tickets remain valid for their original bounded scopes; archiving them does not assert the redesign is delivered.

Unchanged: Linux/macOS-only host scope, provider-neutral small kernel, SQLite worker ownership, short transactions, durable intent/outcomes, result provenance and ordering, generation fencing, and agents as in-process tasks rather than subprocesses. No exactly-once external-effect or cancellation-as-rollback promise is introduced. ADR-0003's future Wasmtime/WIT guest boundary remains separate: broad native authority does not silently grant ambient authority to guests, packages, or remote callers.

## 1. Foreground emissary and background work

“Emissary” is the working name for the main conversational agent. By default it routes substantive work to durable background workers while remaining available for questions and directions. It may inspect files and task/worker status but has no direct file-mutation or arbitrary program-execution tools. Local jj mutations are delegated too; there is no special coordinator-write exception.

The emissary decides whether to reuse a worker, create another, or fan out. Remove `/code`, `/fanout`, and `/spawn` as product entry points. Provide a generic agent-facing delegation/task interface rather than requiring the user to operate scheduler primitives. Existing spawn/await/message/input mechanisms may remain internal if useful; tool consolidation must preserve durable task identity and ordering rather than create a speculative workflow framework.

A foreground conversation must not be parked behind a worker's whole task. Keeping the terminal repainting while user messages wait for child completion is insufficient. One turn per agent remains serialized; foreground availability does not promise concurrent model requests within the same conversation. Background agent work stays in the same Demi process; this is not daemon/background-process execution after app exit.

A TUI slash action toggles direct-work mode for the current app session. In direct mode the foreground agent may perform work itself and still delegate at its discretion. The toggle governs subsequent work and does not silently cancel, transfer, or change the model of existing workers. Reopening returns to delegation by default. The exact command name remains an implementation-design item.

Viewing an agent selects the input target: ordinary text goes to the currently viewed agent. Make that target prominent and make return to the emissary easy. Busy-worker input may queue; do not silently reroute it or promise immediate conversation with a worker already executing a turn.

## 2. Native authority and trust

Normal coding sessions permit reads, edits, and program execution without individual approvals. Direct file tools use ordinary OS-user access, including outside the project directory. Workers inherit effective task authority automatically; no registration/grant/regrant dance or per-child permission configuration belongs in the normal workflow. The emissary's restricted tool palette is a role constraint, not the upper bound of task authority inherited by workers.

The initial working directory and a jj workspace are execution context, **not confinement**. Commands, build scripts, tests, and their children can access the launching user's files, credentials, network, and local services. The end user may run the whole harness inside an externally managed sandbox/container/VM or impose OS quotas. Demi must not claim that cwd, `.gitignore`, command classification, environment filtering, or model instructions create isolation.

This is a deliberate replacement of the old native permission policy, not a hidden automatic granting of old eligibility rows. Preserve host-owned identities, role restrictions, session worker limits, and correct result fencing. Models cannot authorize their own limit expansion. Old approval/grant records never authorize the replacement policy. No old-database migration is required; unsupported older state may require new disposable state, which must not be deleted automatically.

## 3. Model pool, presets, and advisors

Configure an eligible pool of genuinely supported/usable models, plus explicit **default** and **cheap** presets. Read the default presets from user configuration at startup. Make both easy to override for the active TUI instance without silently rewriting saved configuration.

Changing the session default applies to subsequent emissary turns and future default-model worker assignments. Existing workers retain their selected models; in-flight provider requests are unchanged. Ordinary automatic delegation chooses default or cheap. A user may explicitly name another eligible model in the task. Honor the requested identity/thinking/context constraints or report that they cannot be satisfied; do not invent a model or silently substitute an expensive fallback.

Use the inspected `pi-extensions/extensions/model-query` approach as a behavioral reference: select from an actual eligible registry snapshot; resolve canonical/fuzzy model identities; validate thinking/context requirements. Its ID-derived intelligence ranking is a policy heuristic, not measured quality or price. In particular, a relative `lower` query can fall back to the same tier, so it is not a substitute for the explicitly configured cheap preset. Define handling of unfamiliar model IDs and configurable ranking without assuming all Pi providers are implemented in Demi.

Any agent may call an **advisor** tool to seek questions, research, or additional reasoning. Advisors may escalate to other eligible pool models without a per-escalation prompt. They have all ordinary work tools and are instructed to behave read-only; this is an advisory role, **not enforced read-only capability isolation**. Do not label their output/operations as guaranteed nonmutating or treat this routing policy as a hard spending ceiling. Advisor calls still obey session worker limits and durable lifecycle rules.

## 4. Worker limits

Configure maximum concurrent running workers and maximum fan-out. Advisors count as workers. Preserve capacity for the foreground emissary; worker saturation must not strand the conversation. Waiting agents must not unnecessarily hold active execution capacity.

When a request exceeds the configured limit, present a concrete permit/deny choice for extra workers. A permitted increase applies only to this app session, until close/reopen; it is a finite limit change, not removal of all limits. Denial returns meaningful capacity information so the agent can use fewer workers or work sequentially rather than fail the whole task. Coalesce equivalent pending requests and avoid repeated approval loops. Exact defaults, counting rules, and ceiling values belong in the implementation contract and tests.

Concurrency and fan-out bounds are not dollar budgets. Do not advertise guaranteed monetary limits; model selection, context growth, repeated calls, and advisors can still increase cost.

## 5. jj-first workspace coordination

The harness's VCS/workspace tooling uses **jj only**, including repositories with colocated Git metadata; do not add a separate Git orchestration implementation. Require existing jj for this tooling. Do not initialize or convert a user's repository automatically. Basic shared-directory work can remain available without jj; separate managed workspace operations explain the prerequisite.

The emissary chooses shared work for disjoint assignments and separate jj workspaces for conflicting/concurrent implementations. A worker receives its assigned directory/workspace explicitly. Delegate creation, integration, cleanup, and semantic conflict repair to workers; use cheap models for bounded mechanical work, not a blanket assumption that all integration is trivial.

Version-control operations need explicit workspace/base/result ownership and coordination. Do not allow uncoordinated mutations of shared repository lifecycle state, delete user-owned workspaces, or overwrite unrelated dirty work. Separate workspaces reduce working-file collisions but do not isolate shared build caches, external services, home files, or network effects. A clean textual merge is not proof of semantic correctness; integration needs appropriate checks.

## 6. Useful file tools and ordinary Unix shell

Replace the legacy writer's direct-child/existing-nonempty/512-byte-only product limits with ordinary useful coding file tools, including nested files and creation. Keep truthful, bounded tool-result handling and safe ordinary save/error behavior without rebuilding registration or exact-approval bureaucracy. Define stale-edit handling and arbitrary existing user changes deliberately; ordinary file updates do not become exactly-once or strict filesystem CAS.

The execution tool accepts ordinary Unix shell command text, including pipelines/scripts, and the assigned working directory. It has an agent-supplied optional timeout in **seconds**. Omission means **no deadline**; do not insert an undocumented default. Provide cancellation and running/elapsed status. Cancellation/timeout requests termination but cannot guarantee rollback or containment of descendants that escape normal process-group cleanup.

The shell receives the **fully inherited environment** of the launching process, not the old fixed allowlist and not a silently credential-stripped environment. Variables such as a launch-environment provider key are therefore directly available to commands and descendants. Do not additionally leak unrelated open database/provider descriptors or gratuitously print environment/secrets into diagnostics. Full inheritance is not a general secrecy guarantee.

Capture full stdout/stderr in private temporary output files with **no harness log-size cap**. A runaway command can consume available disk space; external quotas are the user's responsibility. File creation/write/disk-full failures must be surfaced honestly, not reported as complete captured output or successful recording. No timeout plus unbounded capture is an explicit risk acceptance, not a resource-safety claim.

Return a bounded first-N/last-N excerpt, a deterministic omission marker, and the full-output file location so the agent can read/search it when needed. The marker is not an LLM-generated summary. Choose and document byte/line bounds, UTF-8 handling, stdout/stderr layout, live output behavior, and short-output deduplication in the shell ticket. The model/TUI return remains bounded even though the file is not size-capped.

The full log is ephemeral: it may disappear after restart or cleanup. Persist the bounded result and observed exit/timeout/cancel outcome through the normal durable protocol. A missing artifact is not evidence that a completed command became uncertain, and a surviving log is not proof of an unrecorded final outcome. Report missing artifacts gracefully. Do not require durable full-output storage or copy it into the database as a workaround.

## 7. Conversation tree and context

Remove public CLI `search` as the user navigation workflow. Adopt a branch-aware transcript navigator, with double Escape as the requested entry gesture and a discoverable TUI action. Preserve previous branches; selecting/editing an earlier user message creates another path, while laterally selecting an existing path restores its conversation context. Only the active path supplies ordinary model history; do not silently inject abandoned branches.

Conversation navigation **does not restore files**, move jj revisions, replay tools, or reverse external effects. Make divergence between historical messages and current workspace state clear. A jj workspace, a worker, and a conversation branch are separate identities.

Browsing history does not stop or retarget work. Activating another execution branch waits for affected running workers to finish or for the user to explicitly stop them. Do not quietly cancel them as a side effect of opening the tree. Resolve event/result attachment and quiescence before activation; old results remain attached to their originating task/branch.

Use fresh branch-local worker context by default after branching. Old worker history stays inspectable; reusing an abandoned-branch worker is not an automatic optimization. Explicitly importing old findings must retain provenance. Worker reuse within a branch remains the emissary's choice.

Automatically compact long model context, and expose optional TUI `/compact` with focused instructions. Preserve original transcript/tree history. Summaries are nonverbatim, source-bound, branch-relative context, not rewritten original evidence, successful tool outcomes, or filesystem checkpoints. Summarization may incur provider usage. Do not use a fixed tiny message window or require users to author summary files manually as the normal workflow.

## 8. Interruption and recovery

Restore conversation/task state **paused** on reopen. Do not schedule provider calls, commands, or other unfinished sessions' work merely because the app opened. The UI offers explicit continuation without `recover`, invocation-ID repair, evidence strings, or `close-*-call` steps.

When an operation's outcome is uncertain, show the affected task and exact operation in understandable terms, plus:

- **Retry:** the user explicitly requests repetition of that operation as a **new linked attempt**. Warn that effects or provider billing may already have occurred and an old process may still be running. Preserve the old attempt's uncertainty/evidence; do not reset its ledger row, forge a result, or infer it never started.
- **Stop:** stop further task work and request cancellation of tracked work; do not claim this reverses changes or guarantees orphan termination.
- **Let the agent decide:** supply the interruption context/evidence and let the model investigate and choose how to repair working state under normal task authority. Do not require a separate operator-evidence reconciliation command, fabricate proof, or claim exactly-once recovery.

Bookkeeping repair and missing call/result handling are harness-owned. Preserve provenance, ordering, known observations, and late-result fences internally. No ambiguous operation is blindly replayed on startup, tree navigation, or a model-independent retry loop. Explicit user Retry is distinct from agent-led recovery decisions and neither erases uncertainty about the old effect.

## 9. Skills, prompt templates, and slash discovery

Replace the `resources` administration/apply CLI with native user/project discovery and TUI/model consumption. Text-only project skills and prompt templates are discovered **automatically**, without a project trust prompt. Advertise skill name/description; load full instructions lazily when relevant, and allow explicit selection. Prompt templates expand into user input. Define conventional locations, overrides, collisions, reload, and companion-file resolution in the resource ticket; use the Agent Skills format where appropriate rather than inventing executable skill behavior.

Skills/prompts are potentially hostile instructions, not executable plugins, permissions, or proof of safety. Automatic discovery does not authorize installing packages, starting MCP servers, loading executable extensions, or broadening future guest imports. Preserve source provenance and model-context distinctions without the old COMMAND_ID/AGENT_ID/JSON-file owner workflow.

A command popover appears above input **only when `/` is the first input character**. A slash in ordinary prose must not summon it. Search/filter commands and display concise descriptions and argument hints. Tab or Enter on a highlighted result inserts it into the editor; executing requires a subsequent submission. No cancellation or other action runs merely from browsing suggestions.

Provide contextual keyboard handling: completion owns Tab/arrows while open; dismissal does not accidentally cancel work or trigger history navigation. The tree double-Escape gesture must coexist with editor/modal dismissal. Include implemented built-ins, skills, and prompt templates in discovery without advertising unavailable future commands or reintroducing `/code`, `/fanout`, `/spawn`. Exact filtering, literal leading-slash entry, unknown-command behavior, and collision resolution remain bounded UI design items.

## 10. TUI-first public CLI — breaking MVP replacement

The MVP product is **TUI-first**: launching/resuming the UI and essential configuration flags, not a new headless runner or a flat database-administration API. Retire `demo`, `context`, CLI `search`, `resources`, public workspace grant/check/registration, review/dispatch commands, `close-*-call`, and raw effect/recovery/reconciliation commands from the normal product interface as their TUI replacements land. Put agent/transcript inspection and meaningful execution history/status in the TUI. Internal storage/search/effect mechanisms can remain when useful; deleting a command does not require deleting necessary same-version durability machinery.

Old CLI/API/database/config compatibility and migration are not MVP requirements. No compatibility messages/shims or old-schema conversion gate is required. Unsupported older database/config formats may be rejected with clear guidance that new disposable state is needed; never automatically delete user files/databases or promote old approval/grant records to new authority. Reopen of supported current-version state remains paused and must preserve known outcomes, provenance, uncertainty and fences without blind replay. Existing offline tests remain historical evidence for their original behavior, not compatibility gates. No live-provider call, credential inspection, manual smoke, or real-user-workspace execution is authorized by this documentation revision.

## Implementation and acceptance

Implementation tickets DMI-031–042 separate policy/native authority, foreground orchestration, model resolution, jj workspaces, file tools, shell execution, branch navigation, compaction, recovery, skills/prompts, slash discovery, and CLI retirement. DMI-015 remains In progress and must validate the **new** vertical workflow before MVP/Self-host promotion. Its old offline suite stays historical evidence, and the old missing-key manual-smoke instruction is no longer the next product task.

Use deterministic fixtures, disposable databases/directories/jj repositories, and no credentials or external network for automated gates. Keep current Linux-only adapter gaps explicit until replacement macOS behavior is implemented/tested; do not claim parity from this decision. Independent review and observed validation remain required. No general UI framework, broad capability registry, automatic VCS conversion, monetary accounting framework, or daemon architecture is a prerequisite for these scoped changes.
