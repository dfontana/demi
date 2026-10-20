> **Historical legacy-workflow reference — not a runnable guide to the current TUI.** This file preserves former CLI/TUI commands and bounded implementation history. The TUI-specific `--read-workspace`, `--write-workspace`, `--process-workspace`, `--process-policy`, `/code`, `/fanout`, and `/spawn` paths described below have been retired and are **historical, non-runnable product examples**. Legacy owner CLI configuration/review/dispatch commands remain pending DMI-042, but do not activate or authorize the current ordinary-native TUI path. Read the root [README](../README.md) for current behavior and [STATUS](../STATUS.md) for implementation evidence. Read [ADR-0005](decisions/0005-low-friction-tui-and-native-execution.md) for the accepted target contract. Nothing here authorizes live provider calls, credential inspection, or operations on a real user workspace.

# Demi

A minimal Rust coding-agent project: a small durable kernel, first-class in-process agents, and replaceable interfaces. **Durable multi-agent foundation with an opt-in OpenAI adapter; the complete coding workflow remains gated.**

The destination is a delegation-first assistant with SQLite-backed searchable context and capability-scoped Wasmtime extensions for tools, providers, frontends, input, rendering, and skills. Ratatui is the first frontend, not the core architecture.

## Platform scope

**Linux and macOS only. Windows is explicitly out of scope** for implementation, testing and releases; Demi does not maintain Windows-specific code paths. The workspace rejects other host targets at compile time. Upstream dependencies may still list Windows packages in Cargo lockfiles; those are not Demi platform support.

Validation so far is on Linux. The confined filesystem and persisted workspace-identity backend is currently Linux-only; macOS remains in scope but these operations fail closed until a safe native backend is implemented and tested.

## Try the foundation

Requires Rust **1.96+** (tested on 1.96.1) and a C compiler (SQLite is bundled). The independent kernel still supports Rust 1.89.

```sh
cargo run --locked -- demo
cargo run --locked -- tui
```

These default commands need no credentials or network model calls. The scripted provider echoes input after a short delay; `ask: Which language?` demonstrates a durable user-input wait.

**Historical bounded acceptance:** DMI-012/013/014 are Done within their original Linux context/search, native resource API, and in-process Client scopes. Fresh independent Sol xhigh review of integration `uqtozrup` (against `ff0eefbe`) returned CLEAN in round 1 with zero integration fixes. Parent validation passed 425 workspace / 189 core MSRV tests, fmt, strict Clippy, build and Unix PTY; 20 repetitions each of five focused binaries passed (100 suite runs / 1,280 checks). See [scoped evidence](../STATUS.md#mvp-context-resources-client-integration). These results do not validate ADR-0005 or the full coding workflow.

**Historical baseline:** Process-library/resource-consumer baseline `mzlrtzty` (`d6608e92`) passed 491 workspace tests (10 ignored) and 228 core MSRV tests, without a new merged review. The later default-off Linux Process product path and original DMI-015 offline gate were separately accepted; DMI-010 remains Done for that bounded scope. The old manual gate was authorized only within dated bounds and blocked by a missing key and separate operation approvals; it is now **held**, not current implementation work. Its authorization does not transfer to redesigned live testing. See the [retained authorization history](research/mvp-workflow.md#current-authorization-and-blocker--2026-10-18), [runtime acceptance](../STATUS.md#process-product-and-offline-mvp-acceptance), and [integration baseline](research/resource-consumer.md#combined-parent-integration-baseline). Resource application remains explicit owner User input in shipped code. Current next actions are in [STATUS](../STATUS.md#next-bounded-action), not this historical workflow.

### Historical TUI workspace/Process-option examples — retired flags are non-runnable

The old Read/Write/Process workspace flags in this section document a former product path and are no longer accepted by the current TUI. OpenAI provider selection itself remains available, but do not use these legacy flags as current instructions; see [README](../README.md) for the present product path.

### Opt in to OpenAI

Set `OPENAI_API_KEY` through your environment/secret manager, then select an available Chat Completions model explicitly:

```sh
cargo run --locked -- --db .demi/openai.sqlite tui --provider openai --model MODEL
```

This sends bounded conversation context to OpenAI and may incur cost. Use a separate database to avoid sending existing scripted conversations: ready agents in the selected store are scheduled at startup. Keys are not accepted on the command line. The adapter has been tested against local HTTP/SSE fixtures, **not a live provider**. Selecting OpenAI alone does not expose workspace tools. The TUI's explicit `--read-workspace SCOPE` option enables three bounded native reads for one registered scope; each agent needs an exact Read grant, and child grants are never inherited. The bounded Linux product Write activation is **accepted (2026-10-17)** and explicitly opt-in: `--write-workspace SCOPE` enables one proposal-only file-edit route, optionally alongside Read only when both opaque scope IDs match. Store open/migrations happen first; startup validates/reconstructs the selected registration before provider/model/credential construction, then starts the runtime and only afterwards creates the frontend root/enters the terminal. Invalid, replaced or unsupported registrations fail closed. Reads retain their existing mixed-scope denial behavior; Write proposals are offered only to agents whose current per-agent Write grant exactly matches the selected scope. Write-only selection does not expose model-facing reads. The TUI can park an approval but cannot approve or execute it; the scripted provider never proposes edits. Parent validation and independent Sol xhigh CLEAN review accept this bounded Linux increment, not full DMI-010 completion or a complete coding agent. See the [accepted evidence](../STATUS.md#product-write-activation). Ready agents throughout the selected database are scheduled normally, not only the visible TUI root.

An explicit trusted library caller can still opt into a proposal host or a writer independently. The core/runtime, registered file preflight, library `write_parked`, `ApprovedFileWriteHost`, and provider-free `Runtime::start_write_dispatch` are separately accepted within their documented boundaries; their approvals and Store APIs are trusted-local, not authenticated proof of user presence. Product dispatch is a separate offline CLI operation after an owner decision. Owner workflow: configure the exact per-agent Write grant offline, start TUI with `--write-workspace SCOPE`, quit and inspect `effects --agent ID`, then run `review-file-edit APPROVAL_ID`; if approved, explicitly run `dispatch-file-edit APPROVAL_ID --write-workspace SCOPE --confirm` with the TUI closed. Approval itself remains inert. The bounded test-only Linux subprocess dispatch/failure/restart/privacy/drain checkpoint remains historical evidence at **334 workspace / 156 core MSRV tests**, separate from the accepted product increment. See the [current activation handoff](research/approved-effects.md#product-write-activation-dmi-010) and [accepted subprocess checkpoint](research/approved-effects.md#offline-subprocess-write-acceptance-dmi-010).

The supported Write path remains Linux-only and replaces direct children that are existing, nonempty UTF-8 single-link files (512 bytes per side and ordinary supported metadata); it is ordinary atomic-save, not strict CAS. A crash may leave a `.demi-write-*` file for manual inspection; macOS fails closed without writing. Private before/root/diff/approval bytes stay outside provider projections, but the original model path/replacement proposal remains potentially sensitive ordinary context. Selecting an external provider is a separate network opt-in; workspace content may be persisted locally and sent to that provider. Redaction is limited, not general secret detection. Interrupted provider calls require explicit retry and may duplicate billing. Ambiguous parked writes require explicit pair closure and effect reconciliation before Retry. Process product flags and owner review/dispatch are accepted within the bounded default-off Linux contract; they remain opt-in. The integrated root passed parent validation (523 workspace tests / 17 ignored; 228 Rust 1.89 core tests) and fresh independent review. DMI-010 is Done within this bounded scope; native evidence gaps and the unsandboxed/macOS-fail-closed limits remain explicit.

### Historical Process product — accepted bounded Linux scope (retired TUI flags)

The current root adds an explicit default-off product path on top of the separately accepted trusted-library implementation. DMI-010 is Done within this documented Linux product/library contract; this does not claim authenticated human presence, a sandbox, macOS parity, or closure of the full native fault matrix. The default scripted TUI/demo never proposes Process, and saved grants alone do not enable it. Owner setup (close the TUI for offline commands; use a disposable registered Linux workspace):

```sh
cargo run --locked -- --db .demi/context.sqlite register-workspace /absolute/disposable/repo --confirm
# Copy SCOPE from registration output and AGENT_ID from `agents`.
cargo run --locked -- --db .demi/context.sqlite grant-process-workspace AGENT_ID SCOPE --confirm
cargo run --locked -- --db .demi/context.sqlite process-workspace-grant AGENT_ID
cargo run --locked -- --db .demi/context.sqlite tui --provider openai --model MODEL --process-workspace SCOPE --process-policy /absolute/policy.json
```

The strict policy JSON fields are `version`, `executables`, `path`, `home`, `cargo_home`, `tmpdir`, `authority`, `network`, and `output`. Use `version: 1`, absolute normalized allowlisted executable/PATH entries and absolute configured home/cache/tmp directories, and the exact fixed values `same-user-unconfined`, `ambient-unrestricted`, and `provider-context` for the last three fields. Unknown fields are rejected. Do not put credentials in the policy. Optional Read/Write/Process scopes must be the exact same opaque ID; a different registration ID is rejected even for the same physical root. All scope comparisons happen before policy loading, provider/credential construction, recovery/scheduling, root creation, or terminal entry. A Process grant is eligibility only, not consent; grants are independent and never inherited. The TUI can only park a genuine proposal; it cannot approve or execute it. The scripted provider never proposes Process.

After closing the TUI, discover the exact approval ID using `effects --agent AGENT_ID`, then run `review-process APPROVAL_ID` on private stdout. The complete sensitive request is ASCII-escaped and bounded to 128 KiB; do not redirect it. Approval requires these exact LF-terminated lines, each at most 64 bytes; `deny` or `abort` is accepted at each step and EOF aborts:

```text
ack-ambient-authority
ack-unrestricted-network
ack-provider-output
approve
```

Approval remains parked at `Intent`/`waiting_approval`. Close the review process before explicit provider-free dispatch:

```sh
cargo run --locked -- --db .demi/context.sqlite dispatch-process APPROVAL_ID --process-workspace SCOPE --confirm
```

Exit zero means the exact original result pair recorded an observed zero exit **after joined cleanup**; no provider follow-up is run. A completed exact resubmission is event-free and does not reopen obsolete paths or repeat execution. A fully observed nonzero exit, signal, timeout, or output limit is paired as a known result but returns nonzero: inspect it; it is not `Unknown`, rollback, or permission to repeat. `Started`/`Unknown` is never replayed. If final output fails, inspect persisted state rather than retrying. The dispatch command uses no provider/key, recovery, or Ready-agent scheduling; join has no timeout.

**UNSANDBOXED:** cwd is not confinement; the process and children retain ambient same-user filesystem and unrestricted network authority. Build/test code can execute; credentials and local services are not isolated. Output is untrusted, stored/searchable, and may reach a later provider. Same-user CLI/stdin does not authenticate presence. Process-group escape, crash orphans, and indefinitely blocking/uninterruptible joined cleanup remain possible. Linux only; macOS fails closed, Windows is out of scope. The detailed [product contract, evidence, and gaps](research/process-product.md) and [accepted library handoff](research/process-implementation.md#accepted-process-library-implementation-2026-10-18) are distinct. DMI-015's original offline gate remains historical acceptance, not MVP completion or redesign validation. Its former missing-key/manual-provider gate is **held** under ADR-0005; no key remediation or new live run is requested here. See the [dated authorization history](research/mvp-workflow.md#current-authorization-and-blocker--2026-10-18), [runtime acceptance](../STATUS.md#process-product-and-offline-mvp-acceptance), and [rebaselined MVP workflow](research/mvp-workflow.md).

The fresh independent review found one low-severity test-portability issue: portable Process CLI parser/error tests were behind a Linux-only test gate. They were extracted unchanged into `crates/demi-cli/tests/process_cli.rs`, which is portable across Linux/macOS; no production defect or production-code fix was found. The final validation and parent repetition evidence are recorded in [STATUS](../STATUS.md#process-product-and-offline-mvp-acceptance). No macOS compile or run is claimed.

The host-neutral core/native API remains accepted for trusted library callers: `demi_workspace::registration::grant_process`, strict `ProcessPolicyV1`/`load_policy`, `startup::prepare_with_process`, `NativeProcessProposalHost`, `Runtime::start_with_process_proposals`, `Runtime::start_process_dispatch`, and `dispatch_approved_process`. Same-user Store APIs are trusted, not authenticated consent. Its independent library evidence and limitations remain in the [accepted implementation handoff](research/process-implementation.md#accepted-process-library-implementation-2026-10-18).

Historical TUI controls (removed from the current product parser; non-runnable):

- `/spawn worker Explain this repository` creates a child under the viewed agent.
- `/code TEXT` delegates one child before root model work; `/fanout N TEXT` explicitly requests a bounded sibling batch. These are task policies and do not expose the separate library writer.
- **Tab / Shift+Tab / arrows** select an agent; `/root` returns to the main agent.
- Plain text sends to the viewed agent; `/steer TEXT` queues input for its next turn boundary.
- `/cancel` cancels the selected subtree; `/retry` explicitly retries interrupted work and may duplicate provider cost.
- **PageUp / PageDown** scroll; **End** follows new messages.
- `/quit` or **Ctrl+C** exits. The input editor currently supports append/backspace, not modal editing.

Data defaults to `.demi/context.sqlite`. Use `--db /path/to/context.sqlite` for a separate store. Close the TUI before using inspection, grant, review, or dispatch commands: one Store owns a database at a time.

```sh
cargo run --locked -- agents
cargo run --locked -- transcript <agent-id>
cargo run --locked -- search <root-id> "literal phrase"
```

### Bounded search and explicit manual context summaries (DMI-012)

Search is literal retrieval, not prompt assembly. The CLI emits a JSON page with `through` (append watermark), `hits`, and optional `next_after`; pass both cursors to continue without including later appends:

```sh
cargo run --locked -- --db PATH search ROOT_ID 'café' --agent AGENT_ID --limit 20
cargo run --locked -- --db PATH search ROOT_ID 'café' --agent AGENT_ID \
  --after NEXT_AFTER --through WATERMARK --limit 20
```

Summary creation is offline and explicit. Inspect the exact source export, author a local summary yourself, then commit it against the source basis. `compact` never invokes a model; it selects the saved summary, which remains labeled untrusted and non-verbatim in provider context:

```sh
cargo run --locked -- --db PATH context source AGENT_ID THROUGH_ASSISTANT_ID > source.json
# Write summary.txt after inspecting source.json; keep private data out of summaries.
cargo run --locked -- --db PATH context compact COMMAND_ID --source source.json \
  --summary summary.txt --provenance owner/manual-v1 --confirm
cargo run --locked -- --db PATH context selected AGENT_ID
cargo run --locked -- --db PATH context state AGENT_ID
# Explicitly select an existing version or clear the selection:
cargo run --locked -- --db PATH context select COMMAND_ID AGENT_ID GENERATION \
  --summary SUMMARY_ID --confirm
cargo run --locked -- --db PATH context select COMMAND_ID AGENT_ID GENERATION --confirm
```

One original-message prefix per agent is supported (at most 256 entries / 1 MiB); summary text is capped at 8 KiB and the remaining transcript suffix must fit the current 16-entry / 64 KiB projection. Search-only retention does not erase source messages. See the [DMI-012 contract and current evidence](research/context-compaction.md).

### Native skill and prompt resource API (DMI-013)

A separate explicit owner CLI now consumes the native resource API; there is still no automatic provider-context injection. The owner supplies a strict JSON file naming absolute source roots (no home, CWD, repository, or `.pi` discovery), then lists metadata or applies exactly one selected resource. For example, source configuration may contain:

```json
{
  "include_untrusted_sources": false,
  "sources": [
    {
      "id": "owner-skills",
      "kind": "skill",
      "scope": "global",
      "trust": "trusted",
      "root": "/absolute/owner/skills",
      "enabled": true
    }
  ]
}
```

Use the absolute config path for either command; the prompt variables file is also an absolute JSON object mapping identifiers to string values:

```sh
cargo run --locked -- --db PATH resources list --sources /absolute/owner/sources.json
cargo run --locked -- --db PATH resources apply COMMAND_ID AGENT_ID \
  --sources /absolute/owner/sources.json --skill review --confirm
cargo run --locked -- --db PATH resources apply COMMAND_ID AGENT_ID \
  --sources /absolute/owner/sources.json --prompt inspect \
  --variables /absolute/owner/variables.json --confirm
```

Apply sends exactly one selected skill or rendered prompt, including provenance and an untrusted marker, as ordinary User input through the local Client. It never reads companion references automatically, starts a provider, recovers/schedules turns, changes grants, or silently truncates: the whole encoded message must fit 12 KiB. Submitted text is durable and searchable and may reach a provider only after a separate later provider start. `SourceTrust` is caller-declared, not authenticated safety. See the [consumer command contract and evidence](research/resource-consumer.md) and its [combined-baseline handoff](research/resource-consumer.md#combined-parent-integration-baseline).

The native Rust API remains separately available for trusted host code; discovery returns bounded metadata, and selected text always includes provenance and an untrusted marker:

```rust,ignore
let catalog = ResourceCatalog::load(
    vec![SourceConfig::new(
        "global-skills",
        ResourceKind::Skill,
        ResourceScope::Global,
        SourceTrust::Trusted,
        global_skills_root, // explicit absolute PathBuf; no CWD discovery
    )],
    DiscoveryPolicy::exclude_untrusted(),
)?;
let descriptions = catalog.resources();
let skill = catalog.select_skill("review")?;
let instructions = skill.instructions();
let checklist = skill.read_reference("references/checklist.md")?; // separate explicit read
```

A `PromptTemplate` is separately selected with `select_prompt_template`, then rendered by literal named-variable substitution; it is not executable code. Source trust is caller-configured, not authenticated identity. The native implementation is Linux-only today and fails closed on macOS. See the [`demi-resources` contract and limits](research/native-resources.md).

### Host-derived local Client API (DMI-014)

The TUI, CLI inspection and demo use the host-neutral in-process Client. Native integrations can derive an owner capability from `Store`, attenuate it to one root, submit typed commands, and bootstrap durable events from an atomic snapshot cursor:

```rust,ignore
let owner = store.local_client(); // trusted native bootstrap, not RPC authentication
let client = owner.for_root(root_id).await?;
let view = client.snapshot(agent_id).await?;
let mut follower = client.follow(view.cursor, 128)?;
let batch = follower.next_batch().await?; // pull-based bounded durable replay
```

To submit owner input, call `client.submit("send-001", ClientCommand::Send { target_id: agent_id.to_owned(), text: "Please inspect this task".into() }).await?`; keys are idempotent within the same capability scope. Persist a replay cursor with its database identity and scope, and checkpoint only after consuming the whole batch. Progress telemetry is separately bounded/lossy; snapshots are currently unpaginated. `Client::search_page` applies the same root capability on the SQLite worker, including for empty queries. See the [accepted DMI-014 contract and evidence](research/client-api.md). The Client is not an authenticated remote transport.

### Operator effect recovery

Close the TUI before using these commands; the database permits one Store at a time. Recover explicitly, then inspect unresolved effects globally or every invocation state for one agent. Inspection never performs recovery. `effects` emits JSON Lines with a maximum page size of 100; use the last `sequence` as the next `--after` cursor.

```sh
cargo run --locked -- recover
cargo run --locked -- effects --after 0 --limit 50
cargo run --locked -- effects --agent <agent-id> --after 0 --limit 50
cargo run --locked -- resolve-effect <invocation-id> <succeeded|failed|not-started> --evidence "non-secret operator evidence" --confirm
cargo run --locked -- close-native-call <native-invocation-id> --evidence "non-secret closure note" --confirm
cargo run --locked -- --db PATH close-approval-call <unsafe-approval-invocation-id> --evidence "non-secret closure note" --confirm
```

`recover` classifies interrupted work but never replays external effects. Reconciliation requires explicit `--confirm`; evidence is an operator assertion, not rollback or external verification. Never include credentials or secrets. Resolve ambiguous unsafe/reconcilable effects before retrying. `/retry` and retrying provider work can duplicate provider cost.

For interrupted native reads, quit the TUI, inspect `effects`, run `recover`, and use `close-native-call` if a missing result must be paired with an `interrupted` error. That command closes native reads only; it is not for parked Write approvals.

For an interrupted parked approval pair, use `close-approval-call` with the exact unsafe approval/invocation ID shown in `effects --agent AGENT_ID` (not the provider invocation ID or provider call ID; IDs are not inferred from prefixes). Close the TUI first. `Store::open` obtains the exclusive lock and opens/migrates normally, but this command does **not** run `recover`; explicitly run `recover` first if a crash left a started run that needs a durable fence. It does not reconstruct a workspace registration, inspect the typed file request, read/write a target, or check file freshness. Closure is allowed only for an eligible inactive, durably fenced current task/run and agent state; an active pending/approved request is rejected.

The evidence must be non-secret, trimmed-nonempty UTF-8 and at most 2048 bytes. The argv value is locally observable in OS process listings and shell history; it is not a secret channel. Same-user invocation is trusted locally, not authenticated identity or proof of physical presence. Success prints exactly `Interrupted approval call closed; no effect reconciled or agent retried.` The fixed result pair is committed before deferred input; evidence is stored separately in private `approval_calls.recovery_evidence`, not in model context, transcript, events, FTS, or effect output. A repeat with the same evidence is event-free, including after reopen; changed evidence or an already differently paired call fails. Fixed errors do not echo the ID, evidence, paths, private request data, or backtraces. If output fails after commit, a nonzero exit does not prove there was no mutation; inspect the persisted closure through the trusted owner Store API before retrying.

Closure does not change ledger state, agent/run state, decision, or grants. It is not denial, approval, effect reconciliation, scheduling, execution, or Retry. An `Unknown` effect remains unknown until separately reconciled with `resolve-effect`; closure and reconciliation may occur in either order, subject to late-success constraints. Retry is another explicit action after the missing pair is closed and any unsafe ambiguity resolved. Cancellation remains terminal. The command does not validate the writer's filesystem safety, so do not infer fresh-file or macOS parity from successful closure. Parent validation and independent Sol xhigh CLEAN review pass for this bounded closure path. See the [detailed closure contract](research/approved-effects.md#owner-closure-of-interrupted-parked-approval-pairs-dmi-010-partial).

<a id="workspace-configuration-and-explicit-tui-read-opt-in"></a>

### Historical workspace configuration and retired TUI read opt-in — non-runnable product examples

Close the TUI first. For example, create an agent (or `/code` child) in TUI and quit, use `agents` to find its exact ID, then register and grant a scope to that agent. Inspect the result with `workspace-grant`; registration/granting is offline and does not schedule, retry or enable tools. Start the read-enabled TUI explicitly with `cargo run --locked -- --db PATH tui --read-workspace SCOPE_FROM_REGISTRATION`. Ready agents in the selected database are scheduled at startup, not just the currently visible root.

A `/code` child receives no parent grant. To enable its reads, quit, grant that exact child, and restart with the same explicit scope. An idle child needs new input; a child in `needs_attention` needs explicit `/retry`. Grants do not wake or retry agents. A reboot requires fresh registration and explicit regrant. Use the same `--db PATH` for all commands:

```sh
cargo run --locked -- --db PATH register-workspace /absolute/workspace --ignore private --confirm
cargo run --locked -- --db PATH list-workspaces
cargo run --locked -- --db PATH grant-workspace AGENT_ID SCOPE_FROM_REGISTRATION --confirm
cargo run --locked -- --db PATH workspace-grant AGENT_ID
cargo run --locked -- --db PATH revoke-workspace AGENT_ID --confirm
```

Registration returns a fresh opaque scope with saved root identity and policy; grant revalidates it. `workspace-grant AGENT_ID` reports the current `{agent_id, scope, epoch}` as JSON without touching the workspace or recovering/scheduling runs. Null scope with epoch 0 means never configured; revocation retains an advanced epoch. This inspection is not proof of a usable registration or active host. No CWD inference or child inheritance. Linux identity checks fail closed on replacement or unsupported facilities; **reboot requires a new registration and explicit regrant**. New registrations use policy v2: bounded, confined `.gitignore` matching with nested rules and negation, always subordinate to built-in protection and explicit ignored prefixes. Existing v1 scopes retain explicit-only behavior; opt into v2 by registering afresh and deliberately regranting. Rules are reloaded per operation, not saved as file contents in the descriptor. Configuration alone never enables filesystem tools. `tui --read-workspace SCOPE` installs the reconstructed single-scope Read host; `tui --write-workspace SCOPE` installs only the proposal route, and demo/default TUI remain tools-disabled. These mutable filters are bounded, not an atomic snapshot or secret detection. [Policy and bounded-output details](research/read-tools.md#versioned-gitignore-policy).

### Offline Write grant configuration (DMI-010 prerequisite)

Close the TUI and any other Demi process using the same database first; these commands need the exclusive Store lock. Workspace registration remains inert: it saves a registration for separate grants and enables nothing by itself. Use the scope returned by `register-workspace` to configure the distinct per-agent Write grant:

```sh
cargo run --locked -- --db PATH write-workspace-grant AGENT_ID
cargo run --locked -- --db PATH grant-write-workspace AGENT_ID SCOPE_FROM_REGISTRATION --confirm
cargo run --locked -- --db PATH write-workspace-grant AGENT_ID
cargo run --locked -- --db PATH revoke-write-workspace AGENT_ID --confirm
```

Inspection prints exactly one JSON object with `agent_id`, `kind: "write"`, `scope` (`null` or the stored scope), and `epoch`. It reads the core grant only: no filesystem access, registration validation, runtime recovery/scheduling, approval, or fabricated null-grant row/event. Legacy opaque scopes are shown as stored and JSON-escaped. Granting uses the saved registration and fails closed unless its supported full descriptor/policy and pinned root identity reconstruct successfully; this point-in-time check does not read target files, parse current `.gitignore` rules, lock the filesystem, or guarantee a future target. V1/v2 registrations retain their existing policy semantics; no silent upgrade occurs. Revocation is core-only and works even when the root is missing or replaced. On macOS, inspection and revocation remain available, but registration reconstruction for granting fails closed; no macOS execution is claimed.

Every grant or revoke advances the Write epoch, including repeating the same scope or revoking an already-empty grant. A mutation can fence matching pending/approved parked or started approvals: the affected agent needs attention, unstarted work becomes `NotStarted`, and started work remains `Unknown`, with no result pair, rollback, or dispatch. Read and Process grants are independent, children inherit none, and a Write grant is neither per-request approval nor process/network consent or runtime opt-in. Do not blindly retry: if fixed success output fails after a committed mutation, inspect the persisted grant first. Parser, database, and operation errors are fixed safe ASCII and do not echo supplied arguments, root descriptors, private request bytes, or optional backtraces; grant/revoke status output is also fixed and contains no scope.

This is offline owner configuration only. A grant alone constructs no provider/runtime, credentials, recovery, scheduler, terminal, writer, approval UI, executor, or tool offer. Product proposal activation requires the separate explicit TUI scope option; approval and dispatch are separate owner actions. See the [bounded command contract](research/approved-effects.md#offline-write-workspace-grants-2026-10-16) and [accepted Linux product activation](research/approved-effects.md#product-write-activation-dmi-010).

### Check a proposed Write workspace configuration

Close the TUI first. This point-in-time check validates a proposed single Write scope and reports whether the selected agent's existing Write grant matches it; it does not grant permission or enable a runtime:

```sh
cargo run --locked -- --db PATH check-write-workspace AGENT_ID WRITE_SCOPE [--read-workspace READ_SCOPE]
```

If `--read-workspace` is supplied, its opaque scope ID must exactly equal `WRITE_SCOPE`; a different ID is rejected even when both registrations refer to the same physical root. This is an ID comparison only: the checker neither inspects nor changes the Read grant. It reconstructs the saved Write registration and reads the current Write grant. A missing, different, or revoked grant is a successful inspection with `write_grant_matches: false`, not an error. Success prints exactly one JSON object with `agent_id`, `write_scope`, `read_scope` (`null` when omitted), `write_grant_matches`, `write_epoch`, and `product_write_enabled: false`. Unknown/malformed inputs, database failures, invalid registration/identity/policy, and output failures use fixed safe errors. It reads no target files or dynamic `.gitignore` rules and emits no root descriptor, before-state, diff, or target content. The check does not mutate application records; isolated current-schema fixtures remain byte-identical after checks and reopen. Ordinary Store opening can create/migrate/checkpoint a database, so this is not a blanket zero-database-write startup guarantee. macOS registration reconstruction fails closed; the fixture is not evidence of macOS parity.

This checker is **not** Write-enabled startup, a capability, or a durable authorization receipt; its JSON `product_write_enabled: false` correctly describes the check-only operation and remains false even though an accepted explicit product startup path exists. Product Write remains off unless `--write-workspace SCOPE` is selected, regardless of saved grants. That path selects one scope and advertises only when an agent's current Write grant exactly matches it. Write-only selection does not enable model-facing reads; private before-state observation remains host-private preflight data, not provider context. If Read is also selected, the opaque Read and Write scope IDs must be identical. Read, Process, or parent-agent grants do not substitute, and actual dispatch must recheck authorization. Existing Read-tool advertising behavior is unchanged. Product startup is argument parsing → Store open/migrations → scope-compatibility check and full registration reconstruction → provider/model/credential construction → runtime recovery/scheduling → frontend root creation/terminal entry. See the [checker contract](research/approved-effects.md#offline-write-workspace-check-2026-10-16) and [accepted activation handoff](research/approved-effects.md#product-write-activation-dmi-010).

### Historical TUI proposal and offline dispatch workflow (DMI-010; retired product TUI flags)

Close the TUI before offline grant/review/dispatch commands; one Store owns a database at a time. Register the workspace, then explicitly grant its opaque scope to each agent that should be allowed to propose edits. A Write grant alone is not approval or runtime enablement:

```sh
cargo run --locked -- --db PATH grant-write-workspace AGENT_ID SCOPE --confirm
cargo run --locked -- --db PATH write-workspace-grant AGENT_ID
cargo run --locked -- --db PATH tui --provider openai --model MODEL --write-workspace SCOPE
# Optional Read is permitted only with this identical opaque scope ID:
cargo run --locked -- --db PATH tui --provider openai --model MODEL --read-workspace SCOPE --write-workspace SCOPE
```

The default is still off; `--write-workspace` is an explicit TUI opt-in. OpenAI is a separate network/billing opt-in, and the scripted provider never proposes edits. The TUI can park an exact proposal in `waiting_approval` but cannot approve or dispatch it. Quit and discover its exact approval ID through `effects --agent AGENT_ID`, then review it privately:

```sh
cargo run --locked -- --db PATH effects --agent AGENT_ID --after 0 --limit 100
cargo run --locked -- --db PATH review-file-edit APPROVAL_ID
```

Approval leaves the request parked. After closing the review process, dispatch only that exact approved request with its selected scope:

```sh
cargo run --locked -- --db PATH dispatch-file-edit APPROVAL_ID --write-workspace SCOPE --confirm
```

Dispatch is provider-free and does not recover/schedule unrelated ready agents. A successful write leaves follow-up work Ready but unscheduled; restarting the TUI is a separate provider start and may incur cost for Ready agents in that database. If dispatch reports an unknown outcome or output failure, inspect persisted effects/state and never blindly retry. A completed resubmission is event-free and does not repeat the effect; started/unknown outcomes are not replayed. This bounded Linux product activation passes parent validation and independent Sol xhigh CLEAN review. See its [acceptance handoff and limitations](research/approved-effects.md#product-write-activation-dmi-010).

### Library-only registered-workspace startup preparation

`demi_workspace::startup::prepare(&Store, read_scope, write_scope, make_provider)` checks that optional Read/Write scope IDs are byte-equal before reconstructing anything, reconstructs the saved registration once, builds the selected host(s), then invokes the provider factory. Store open/migrations are the caller's earlier responsibility. Failures are sanitized; no grant changes, target reads, dynamic `.gitignore` evaluation, recovery or scheduling happen here. The product TUI Read-only path uses the helper with `write_scope: None`; the accepted product activation passes both selected scopes through this helper and installs both hosts in the combined proposal-only Runtime only when IDs match. The helper itself still prepares hosts/provider rather than starting a Runtime. Raw `Runtime::start*` methods accept an already-built provider and do not establish credential-construction ordering.

An explicit library `write_scope` creates the fixed `FileWriteProposalHost` with its opt-in advertisement. Existing `FileWriteProposalHost::new(scope)` and `WriteProposalHost` implementations remain unadvertised unless opted in. A validated advertisement is snapshotted before recovery/scheduling; the definition is sent to a provider only for an agent whose current Write grant exactly matches that scope. Read, Process, and parent grants do not qualify. The definition exposes only a relative path and replacement request; it is not approval, dispatch, or execution. The accepted default-off Linux product path explicitly opts into this definition with `tui --write-workspace SCOPE`; see the [activation evidence](../STATUS.md#product-write-activation).

### Library-only Write proposal routing

`Runtime::start_with_write_proposals(store, provider, config, host)` routes one matching provider response through a host mapper into durable parking; callers must explicitly advertise a definition, and compatibility hosts remain unadvertised. The TUI uses `start_with_tools_and_write_proposals` to combine the independently scoped Read host (if selected) and proposal-only host. Neither route installs a writer, makes an approval decision, or dispatches an effect. Unsupported/multi-call responses retain conservative handling and existing control calls remain unchanged. The TUI still has no approval or dispatch action; the separate `dispatch-file-edit` CLI command is the explicit owner dispatch surface.

The operation and file scope come from trusted host configuration, not model arguments or CWD. The default file adapter is `demi_workspace::file_edit::model::FileWriteProposalHost::new(scope)`: construction validates the scope string only; it does not open or validate the registration or inspect files. During a matching proposal, Store admission checks the real Store/run/task, a started billable provider invocation with a selected provider, bounded single-call response, call-ID uniqueness, no outstanding work, remaining tool-round budget, and the agent's current separate Write grant. It mints an opaque Store-bound `WriteProposal` with its own approval ID and captures the granted scope/epoch before the host observes files. A grant changed before this admission is evaluated at its then-current value; a grant/epoch change during preflight makes the proposal stale and prevents parking.

For the file adapter, only `replace_existing_file` is mapped. Its arguments must be one strict object containing exactly the string `path` and `replacement` fields; the registered Linux preflight observes an existing file under the saved path policy, with 512-byte before/replacement bounds and the complete-request bound; the separate writer remains limited to direct children. Preflight performs no write. The runtime keeps preflight in the same root/child active slot and supervisor lease as the provider turn. Cancellation, grant changes, runtime shutdown, or drop fence the mapping but do not abort it or release capacity before it joins. A host must join blocking work, including on error; a non-cooperative host can block shutdown, and process/Tokio teardown can lose observations. Host errors/panics are reduced to sanitized durable per-agent failure state, but host logs and Rust panic hooks are outside that guarantee. See the [routing contract and limitations](research/approved-effects.md#library-only-write-proposal-routing-2026-10-16).

On success, the provider invocation is recorded as succeeded and the separate unsafe Write intent remains unstarted in `waiting_approval`, with no decision, result pair, or worker. The owner must close the TUI, discover the exact approval ID with `effects --agent AGENT_ID`, and use `review-file-edit APPROVAL_ID`; approval remains inert. Then, after closing the review process, the owner may explicitly run `dispatch-file-edit APPROVAL_ID --write-workspace SCOPE --confirm`. The TUI itself never approves or writes. This bounded Linux product activation is [accepted](../STATUS.md#product-write-activation), not full DMI-010 completion.

### Provider-free approved Write dispatch (DMI-010 partial)

The owner-only dispatch constructor deliberately has no `Provider` argument:

```rust
let runtime = Runtime::start_write_dispatch(store, config, host).await?;
runtime.dispatch_approved_write(exact_approved_request).await?;
```

It does not call recovery, enumerate/claim/schedule ready agents, construct or invoke a provider, or use Read/proposal routes. It starts inert and dispatches only the exact request explicitly submitted by the owner; it never approves, auto-dispatches, queues a capacity-denied request for replay, or schedules the `Ready` follow-up after success. Existing unrelated running work remains intact and participates in transactional capacity. `Runtime::start_with_approved_writes(store, provider, config, host)` remains the normal provider-enabled constructor with startup recovery/scheduling. The library API is also used by the accepted `dispatch-file-edit` CLI wrapper; it remains provider-free and does not recover or schedule unrelated ready agents. Production uses real Unix signals and a 30-second observation deadline after admission; a signal/deadline fences first, then joins without a drain timeout. See the [detailed contract](research/approved-effects.md#library-only-provider-free-write-dispatch-dmi-010-partial) and [accepted activation handoff](research/approved-effects.md#product-write-activation-dmi-010).

### Review one parked file edit

`review-file-edit APPROVAL_ID` is a standalone CLI owner decision surface for an already-persisted, typed parked file edit. Parked proposals can be created by trusted library APIs and, in the accepted explicit Linux product path, by the TUI's `--write-workspace SCOPE` proposal route. The TUI cannot approve or dispatch them. Close the TUI and any other Demi process using this database before starting: the command holds the Store's exclusive database lock for the entire prompt, but does not hold a SQLite transaction while waiting for input.

Use the same database path as the process that created the parked proposal:

```sh
cargo run --locked -p demi-cli --bin demi -- --db .demi/context.sqlite review-file-edit "$APPROVAL_ID"
```

`APPROVAL_ID` must be the exact approval/invocation ID supplied when the trusted library caller parked the proposal. At the prompt, type exactly one newline-terminated choice: `approve`, `deny`, or `abort`. Approval is allowed only after fresh file, policy, registered-root and original-provider-mapping checks both before and after input, followed by the core's exact-request and live run/Write-grant checks. Approval leaves the request parked (`waiting_approval` / `Intent`); it does not execute or schedule a write. A stale or mismapped but well-typed request remains inspectable as historical and may be denied, but not approved. Malformed typed requests and unsupported macOS file-edit checks fail before prompting, so this command cannot deny them. Denial pairs the original provider call before deferred mail and readies the agent, but does not start a runtime; a later explicit runtime start may schedule follow-up work.

Escaped metadata/root and the whole-file diff are private, unredacted owner output and may contain secrets; all are visibly ASCII-escaped. Do not redirect it to logs or providers. `abort`, EOF (including an unterminated `approve`), and invalid input make no decision; choices are strict, case-sensitive, one-line values of at most 32 bytes, and errors do not echo input. The output is bounded to 64 KiB. Same-user CLI/stdin is trusted by this command, not proof of physical user presence. Review and abort can read current files but add no review bytes to durable events, transcript, search, or logs. The TUI still only labels `waiting_approval`; this command never constructs a provider, recovers, changes grants, dispatches, or writes. On Linux, the checked-in offline subprocess fixtures can be exercised with isolated temporary databases/workspaces and no credentials or network:

```sh
cargo test --locked -p demi-cli --test approval_review
```

## What exists

- Transactional agent hierarchy, command deduplication, transcripts, mailboxes, event log, FTS5 search.
- Bounded in-process provider tasks, one turn per agent, and a reserved root slot.
- Frozen turn input, generation-fenced results, subtree cancellation, and explicit crash recovery.
- Invocation intent/start/outcome ledger, conservative unknown-effect handling and confirmed operator reconciliation.
- Opt-in bounded OpenAI streaming transport; model selection, usage, structured errors and tool-call identity survive restart.
- Schema-v4 host-authorized spawn/await/message/input controls, finite grants/quotas and immutable task/attempt outcomes; schema-v5 durable workspace grants and native read-call records; schema-v6 explicit interrupted-call closure evidence; schema-v7 immutable workspace registrations; schema-v8 approvals; schema-v9 parked Write calls; schema-v10 explicit context summaries and filtered search index. DMI-012/013/014 are accepted and Done within bounded Linux/native API contracts after fresh merged Sol xhigh CLEAN review; see the [acceptance checkpoint](../STATUS.md#mvp-context-resources-client-integration).
- Linux-only owned library writers for approved atomic replacement of supported existing files; each consumes a single-winner receipt. The concrete borrowed-receipt runtime adapter below adds explicit library runtime execution, not a model/UI workflow. See the [approval handoff](research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted) for evidence and limits.
- The core-only parked Write lifecycle exposes trusted-local `approve_parked_approval(exact_request)` and explicit `start_parked_effect(exact_request)`. Approval leaves the run in `waiting_approval`, including across restart; only an explicit start can win a non-Clone `ParkedDispatch`, transition the run to `running`, and consume root/child admission. It remains a distinct receipt from `ApprovedDispatch`. The host can point-check `parked_dispatch_live`; successful completion records fixed `{"ok":true}` under the original provider call ID before deferred mail, while started failures remain unknown and require explicit fenced closure/reconciliation. No automatic dispatch or replay occurs. Trusted-host mapping/revalidation, the library writer, and `ApprovedFileWriteHost` are separately accepted within their library boundaries. The standalone `review-file-edit APPROVAL_ID` command can privately review and approve/deny one persisted request but never executes it; same-user stdin is trusted, not proof of physical presence. The [accepted explicit Linux product activation](../STATUS.md#product-write-activation) lets the TUI park proposal-only edits and the separate `dispatch-file-edit` command explicitly execute an approved file edit. The TUI remains label-only for approval and never writes. DMI-010's Process design remains the reference for this still-shipped legacy path, not the target native policy superseded by ADR-0005; its Linux core/native implementation is accepted for trusted-library use. At this historical Write/Process library checkpoint, product Process was not yet wired. The later default-off Linux product path is accepted within DMI-010's bounded contract; see the [current handoff](research/process-product.md). See the [accepted Process design](research/process-execution.md) and [library implementation](research/process-implementation.md#accepted-process-library-implementation-2026-10-18).
- Durable child-completion notifications and user request/reply waits.
- Native `demi-resources` skill/prompt catalog and the host-derived local Client API (not an RPC/authenticated transport).
- Headless demo, inspection CLI, and interactive Ratatui frontend.

**Not yet:** a complete coding workflow, production Wasmtime host, MCP, Helix input, package management, or a production security boundary. The explicit single-scope TUI read path is partial; default CLI/TUI do not expose files. Awaited results wake parents exactly once; ordinary notifications do not. Interrupted requests require explicit retry; external effects will never be advertised as exactly-once.

## Build and verify

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
python3 scripts/smoke_tui.py  # Unix: real PTY, crash/restart, terminal restoration
```

## Continue building

Use **[STATUS.md](../STATUS.md#pickup-in-one-minute)**, the [roadmap](ROADMAP.md), [active ticket index](tickets/README.md), and [ADR-0005](decisions/0005-low-friction-tui-and-native-execution.md) for current work. DMI-001–014, DMI-031–036, and DMI-040/041 are Done within bounded scopes; DMI-015 and DMI-037 are In progress; DMI-038/039, DMI-042, and DMI-016–030 remain Planned. Fresh exact-CLEAN review and parent validation accepted DMI-032/033/035/036; five findings and their earlier CHANGES_REQUIRED verdicts are retained as historical resolved evidence. DMI-034's execution-directory seam and managed existing-jj lifecycle are Done within the bounded contract, with separate validation evidence. DMI-037's implementation and final six parent-observed Linux checks exist, but it remains In progress and unaccepted after final independent round-3 report-only review returned CHANGES_REQUIRED for one MEDIUM stopped-ancestral-proposal predicate defect. Next: run a separate bounded repair for exact-proven stopped ancestry, add the fork-before-second-cancellation-notice Runtime regression, then obtain fresh review and full validation before dependent DMI-038. See the [final DMI-037 handoff](../STATUS.md#dmi-037-final-review-report-only-2026-10-20); do not treat passing checks as acceptance. The old missing-key/manual-provider gate is held, not the next action or authorization for a redesigned live run. This historical guide does not represent the current TUI command set; see [README](../README.md) for current behavior. Historical Linux validation does not prove macOS parity, redesign acceptance, automatic skills/compaction, or MVP completion. Preserve the independent core MSRV check: `cargo +1.89.0 test -p demi-core --locked`.

- [Architecture](ARCHITECTURE.md) · [ADRs](decisions/README.md)
- [Security and trust model](SECURITY.md)
- [Current core contract](BOOTSTRAP-CONTRACT.md)
- [Pi extension requirements](research/extension-requirements.md)
- [Contributor/agent instructions](../AGENTS.md)

Development uses Jujutsu. Licensing and distribution terms remain an owner decision before public release.
