# Demi

A minimal Rust coding-agent project: a small durable kernel, first-class in-process agents, and replaceable interfaces. **Durable multi-agent foundation with an opt-in OpenAI adapter; not yet a coding agent.**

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

### Opt in to OpenAI

Set `OPENAI_API_KEY` through your environment/secret manager, then select an available Chat Completions model explicitly:

```sh
cargo run --locked -- --db .demi/openai.sqlite tui --provider openai --model MODEL
```

This sends bounded conversation context to OpenAI and may incur cost. Use a separate database to avoid sending existing scripted conversations: ready agents in the selected store are scheduled at startup. Keys are not accepted on the command line. The adapter has been tested against local HTTP/SSE fixtures, **not a live provider**. The default CLI/TUI host can execute four bounded agent-control operations; selecting OpenAI alone does not expose filesystem tools. The TUI can explicitly opt into three bounded native reads for one registered scope with `--read-workspace SCOPE`; agents still need an explicit grant for that exact scope, and child grants are never inherited. Without the flag, TUI and demo remain tools-disabled and the scripted default does not propose reads. Store open/migrations happen first; startup then reconstructs the scope before provider construction (including credential access), runtime recovery/scheduling, frontend root creation or terminal entry. Missing, replaced or unsupported registrations fail closed. One selected host does not serve every saved grant: definitions may be offered to differently granted agents, but the host denies those calls without content. Ready agents throughout the selected database are scheduled normally, not only the visible TUI root. Product CLI/TUI Write dispatch and product model-facing Write offers remain disabled. Separately, an explicit library caller can opt into advertising one Write proposal definition to agents with an exact current per-agent Write-grant match; that offer only requests approval and does not execute. See the library startup/advertising contract below. A separate Linux-only approved atomic writer is accepted only as a trusted library API after a post-staging cleanup fix and fresh independent review; it is not connected to a model offer or UI. The current schema-9 lifecycle adds exact-request owner approval, explicit single-winner start, fenced completion and conservative failure handling for parked writes. The library-only `file_edit::write_parked(&Store, ParkedDispatch)` now connects that distinct receipt to the filesystem writer without converting or cloning it: it checks the live receipt and persisted provider-to-request mapping before filesystem observation, rechecks live authority after staging, then rechecks the path/policy/before-state/root/metadata before rename. Success records the fixed result under the original provider call ID before deferred mail; any started failure returns `parked write failed; outcome unknown`, creates no result pair and is never replayed automatically. This integration is trusted library plumbing, not authenticated owner consent or a decision UI; its parent validation and independent review are accepted within this library-only boundary. A concrete `ApprovedFileWriteHost` can now perform real Linux writes when explicitly installed by a trusted library caller with `Runtime::start_with_approved_writes`; the adapter has passed required workspace checks and independent integration review within that library-only boundary. The separate provider-free `Runtime::start_write_dispatch` constructor supports explicit owner dispatch without recovery, ready-agent scheduling, or any provider/read/proposal route; it does not enable product CLI/TUI dispatch. The bounded test-only Linux subprocess dispatch/failure/restart/privacy/drain acceptance is accepted at **334 workspace / 156 core MSRV tests**, after fresh independent selector-chosen `openai-codex/gpt-6.1-sol` xhigh **CLEAN** review (two reviews / one review-fix round; zero production fixes). See the [acceptance matrix](docs/research/approved-effects.md#offline-subprocess-write-acceptance-dmi-010). Product activation remains disabled pending its separate final gate. A separate `Runtime::start_with_write_proposals` opt-in routes one matching returned call through preflight to durable parking. Existing hosts stay unadvertised by default; an explicitly advertised host adds its fixed proposal definition to `ProviderRequest.tools` only for an exact current Write-grant match. The route makes no decision and runs no writer. Product CLI/TUI write dispatch and product model-facing Write offers remain disabled; private approval bytes are not projected into provider context, though the original model proposal can remain potentially sensitive conversation context. `write_approved` remains a separate intermediate-completion path. See the [parked-writer contract](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted) and [current adapter details](docs/research/approved-effects.md#concrete-library-only-approved-write-runtime-adapter-2026-10-16). Writes remain Linux-only, direct-child replacements of existing nonempty UTF-8 single-link files (512 bytes per side); this is ordinary atomic-save, not strict CAS, and a crash may leave a `.demi-write-*` file for manual inspection. macOS returns unavailable without writing. Selecting an external provider remains a separate network opt-in. macOS read support fails closed. Workspace content can be persisted in the sensitive local database and sent to an external provider only when explicitly selected. Redaction is limited, not general secret detection. Interrupted provider calls require explicit retry; billing may duplicate. Ambiguous parked writes require explicit pair closure and effect reconciliation before Retry.

In the TUI:

- `/spawn worker Explain this repository` creates a child under the viewed agent.
- `/code TEXT` delegates one child before root model work; `/fanout N TEXT` explicitly requests a bounded sibling batch. These are task policies and do not expose the separate library writer.
- **Tab / Shift+Tab / arrows** select an agent; `/root` returns to the main agent.
- Plain text sends to the viewed agent; `/steer TEXT` queues input for its next turn boundary.
- `/cancel` cancels the selected subtree; `/retry` explicitly retries interrupted work and may duplicate provider cost.
- **PageUp / PageDown** scroll; **End** follows new messages.
- `/quit` or **Ctrl+C** exits. The input editor currently supports append/backspace, not modal editing.

Data defaults to `.demi/context.sqlite`. Use `--db /path/to/context.sqlite` for a separate store. Close the TUI before using inspection commands: one Store owns a database at a time.

```sh
cargo run --locked -- agents
cargo run --locked -- transcript <agent-id>
cargo run --locked -- search <root-id> "literal phrase"
```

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

Closure does not change ledger state, agent/run state, decision, or grants. It is not denial, approval, effect reconciliation, scheduling, execution, or Retry. An `Unknown` effect remains unknown until separately reconciled with `resolve-effect`; closure and reconciliation may occur in either order, subject to late-success constraints. Retry is another explicit action after the missing pair is closed and any unsafe ambiguity resolved. Cancellation remains terminal. The command does not validate the writer's filesystem safety, so do not infer fresh-file or macOS parity from successful closure. Parent validation and independent Sol xhigh CLEAN review pass for this bounded closure path. See the [detailed closure contract](docs/research/approved-effects.md#owner-closure-of-interrupted-parked-approval-pairs-dmi-010-partial).

### Workspace configuration and explicit TUI read opt-in

Close the TUI first. For example, create an agent (or `/code` child) in TUI and quit, use `agents` to find its exact ID, then register and grant a scope to that agent. Inspect the result with `workspace-grant`; registration/granting is offline and does not schedule, retry or enable tools. Start the read-enabled TUI explicitly with `cargo run --locked -- --db PATH tui --read-workspace SCOPE_FROM_REGISTRATION`. Ready agents in the selected database are scheduled at startup, not just the currently visible root.

A `/code` child receives no parent grant. To enable its reads, quit, grant that exact child, and restart with the same explicit scope. An idle child needs new input; a child in `needs_attention` needs explicit `/retry`. Grants do not wake or retry agents. A reboot requires fresh registration and explicit regrant. Use the same `--db PATH` for all commands:

```sh
cargo run --locked -- --db PATH register-workspace /absolute/workspace --ignore private --confirm
cargo run --locked -- --db PATH list-workspaces
cargo run --locked -- --db PATH grant-workspace AGENT_ID SCOPE_FROM_REGISTRATION --confirm
cargo run --locked -- --db PATH workspace-grant AGENT_ID
cargo run --locked -- --db PATH revoke-workspace AGENT_ID --confirm
```

Registration returns a fresh opaque scope with saved root identity and policy; grant revalidates it. `workspace-grant AGENT_ID` reports the current `{agent_id, scope, epoch}` as JSON without touching the workspace or recovering/scheduling runs. Null scope with epoch 0 means never configured; revocation retains an advanced epoch. This inspection is not proof of a usable registration or active host. No CWD inference or child inheritance. Linux identity checks fail closed on replacement or unsupported facilities; **reboot requires a new registration and explicit regrant**. New registrations use policy v2: bounded, confined `.gitignore` matching with nested rules and negation, always subordinate to built-in protection and explicit ignored prefixes. Existing v1 scopes retain explicit-only behavior; opt into v2 by registering afresh and deliberately regranting. Rules are reloaded per operation, not saved as file contents in the descriptor. Configuration alone never enables filesystem tools: only `tui --read-workspace SCOPE` installs the reconstructed single-scope host; demo and TUI without the flag remain tools-disabled. These mutable filters are bounded, not an atomic snapshot or secret detection. [Policy and bounded-output details](docs/research/read-tools.md#versioned-gitignore-policy).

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

This is offline owner configuration only. It constructs no provider/runtime, credentials, recovery, scheduler, terminal, writer, approval UI, executor, or tool offer. Keep product Write offers and CLI/TUI dispatch disabled. See the [bounded command contract and planned operational gate](docs/research/approved-effects.md#offline-write-workspace-grants-2026-10-16).

### Check a proposed Write workspace configuration

Close the TUI first. This point-in-time check validates a proposed single Write scope and reports whether the selected agent's existing Write grant matches it; it does not grant permission or enable a runtime:

```sh
cargo run --locked -- --db PATH check-write-workspace AGENT_ID WRITE_SCOPE [--read-workspace READ_SCOPE]
```

If `--read-workspace` is supplied, its opaque scope ID must exactly equal `WRITE_SCOPE`; a different ID is rejected even when both registrations refer to the same physical root. This is an ID comparison only: the checker neither inspects nor changes the Read grant. It reconstructs the saved Write registration and reads the current Write grant. A missing, different, or revoked grant is a successful inspection with `write_grant_matches: false`, not an error. Success prints exactly one JSON object with `agent_id`, `write_scope`, `read_scope` (`null` when omitted), `write_grant_matches`, `write_epoch`, and `product_write_enabled: false`. Unknown/malformed inputs, database failures, invalid registration/identity/policy, and output failures use fixed safe errors. It reads no target files or dynamic `.gitignore` rules and emits no root descriptor, before-state, diff, or target content. The check does not mutate application records; isolated current-schema fixtures remain byte-identical after checks and reopen. Ordinary Store opening can create/migrate/checkpoint a database, so this is not a blanket zero-database-write startup guarantee. macOS registration reconstruction fails closed; the fixture is not evidence of macOS parity.

This checker is **not** Write-enabled startup, a capability, or a durable authorization receipt; the library startup/advertising helper is documented below. Product Write remains off by default regardless of grants. Any eventual product opt-in must select one explicit Write scope and advertise only when an agent's current Write grant exactly matches that reconstructed scope. Write-only opt-in does not enable model-facing reads; private before-state observation remains host-private preflight data, not provider context. If Read is also selected, the opaque Read and Write scope IDs must be identical. Read, Process, or parent-agent grants do not substitute, and actual dispatch must recheck authorization. Existing Read-tool advertising behavior is unchanged. The product CLI/TUI has no `--write-workspace` argument; it remains unrecognized until the operational gate's final stage. The planned product startup sequence is argument parsing → Store open/migrations → scope-compatibility checks and full registration reconstruction → provider/model/credential construction → recovery/scheduling → root creation/terminal entry. See the [checker contract and remaining gate](docs/research/approved-effects.md#offline-write-workspace-check-2026-10-16).

### Library-only registered-workspace startup preparation

`demi_workspace::startup::prepare(&Store, read_scope, write_scope, make_provider)` checks that optional Read/Write scope IDs are byte-equal before reconstructing anything, reconstructs the saved registration once, builds the selected host(s), then invokes the provider factory. Store open/migrations are the caller's earlier responsibility. Failures are sanitized; no grant changes, target reads, dynamic `.gitignore` evaluation, recovery or scheduling happen here. The current product TUI Read path uses the same helper with `write_scope: None`, retaining its fixed provider-configuration messages. Passing both scopes prepares both hosts only for the identical scope; it does **not** provide a combined Read/Write runtime. Raw `Runtime::start*` methods accept an already-built provider and do not establish credential-construction ordering.

An explicit library `write_scope` creates the fixed `FileWriteProposalHost` with its opt-in advertisement. Existing `FileWriteProposalHost::new(scope)` and `WriteProposalHost` implementations remain unadvertised unless opted in. A validated advertisement is snapshotted before recovery/scheduling; the definition is sent to a provider only for an agent whose current Write grant exactly matches that scope. Read, Process, and parent grants do not qualify. The definition exposes only a relative path and replacement request; it is not approval, dispatch, or execution. No product `--write-workspace` option exists or is accepted.

### Library-only Write proposal routing

`Runtime::start_with_write_proposals(store, provider, config, host)` is an explicit trusted-library opt-in to route one provider response through a host mapper and into a durable parked approval. It adds a `ToolDefinition` only when the host explicitly advertises one; compatibility hosts remain unadvertised. It installs no native read or Write execution, makes no approval decision, and dispatches no effect. It handles only one returned call whose name matches the host's registered operation; unsupported, multi-call, and existing control responses retain their conservative or existing control handling. The application CLI/TUI does not construct this runtime, and the TUI has no approval action or write dispatch.

The operation and file scope come from trusted host configuration, not model arguments or CWD. The default file adapter is `demi_workspace::file_edit::model::FileWriteProposalHost::new(scope)`: construction validates the scope string only; it does not open or validate the registration or inspect files. During a matching proposal, Store admission checks the real Store/run/task, a started billable provider invocation with a selected provider, bounded single-call response, call-ID uniqueness, no outstanding work, remaining tool-round budget, and the agent's current separate Write grant. It mints an opaque Store-bound `WriteProposal` with its own approval ID and captures the granted scope/epoch before the host observes files. A grant changed before this admission is evaluated at its then-current value; a grant/epoch change during preflight makes the proposal stale and prevents parking.

For the file adapter, only `replace_existing_file` is mapped. Its arguments must be one strict object containing exactly the string `path` and `replacement` fields; the registered Linux preflight observes an existing file under the saved path policy, with 512-byte before/replacement bounds and the complete-request bound; the separate writer remains limited to direct children. Preflight performs no write. The runtime keeps preflight in the same root/child active slot and supervisor lease as the provider turn. Cancellation, grant changes, runtime shutdown, or drop fence the mapping but do not abort it or release capacity before it joins. A host must join blocking work, including on error; a non-cooperative host can block shutdown, and process/Tokio teardown can lose observations. Host errors/panics are reduced to sanitized durable per-agent failure state, but host logs and Rust panic hooks are outside that guarantee. See the [routing contract and limitations](docs/research/approved-effects.md#library-only-write-proposal-routing-2026-10-16).

On success, the provider invocation is recorded as succeeded and the separate unsafe Write intent remains unstarted in `waiting_approval`, with no decision, result pair, or worker. For this file adapter, the owner can stop the runtime and inspect/review its parked request using the separate `review-file-edit APPROVAL_ID` command. Approval remains inert; a trusted caller must separately start a Write-dispatch runtime and submit the exact approved request through `dispatch_approved_write`. These library pieces do not constitute a product approval-to-dispatch workflow, and product Write offers/CLI/TUI dispatch remain disabled pending final product activation and its separate independent review.

### Provider-free approved Write dispatch (DMI-010 partial)

The owner-only dispatch constructor deliberately has no `Provider` argument:

```rust
let runtime = Runtime::start_write_dispatch(store, config, host).await?;
runtime.dispatch_approved_write(exact_approved_request).await?;
```

It does not call recovery, enumerate/claim/schedule ready agents, construct or invoke a provider, or use Read/proposal routes. It starts inert and dispatches only the exact request explicitly submitted by the owner; it never approves, auto-dispatches, queues a capacity-denied request for replay, or schedules the `Ready` follow-up after success. Existing unrelated running work remains intact and participates in transactional capacity. `Runtime::start_with_approved_writes(store, provider, config, host)` remains the normal provider-enabled constructor with startup recovery/scheduling. This library increment is not full cross-process acceptance or product activation; next is offline real-subprocess dispatch/failure/restart/privacy/drain acceptance plus independent review, then final product startup/activation wiring and independent review before enabling. See the [detailed contract](docs/research/approved-effects.md#library-only-provider-free-write-dispatch-dmi-010-partial).

### Review one parked file edit

`review-file-edit APPROVAL_ID` is a standalone CLI owner decision surface for an already-persisted, typed parked file edit. Parked proposals can be created by trusted library APIs, including the explicit library-only runtime route above, and offline fixtures; the product runtime has no model-facing Write offer or proposal-creation command. Close the TUI and any other Demi process using this database before starting: the command holds the Store's exclusive database lock for the entire prompt, but does not hold a SQLite transaction while waiting for input.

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
- Schema-v4 host-authorized spawn/await/message/input controls, finite grants/quotas and immutable task/attempt outcomes; schema-v5 durable workspace grants and native read-call records; schema-v6 explicit interrupted-call closure evidence; schema-v7 immutable workspace registrations and standalone owner grant/revoke commands. A bounded `close-approval-call` CLI wrapper now closes an eligible interrupted parked-approval pair; parent validation and independent Sol xhigh CLEAN review pass.
- Linux-only owned library writers for approved atomic replacement of supported existing files; each consumes a single-winner receipt. The concrete borrowed-receipt runtime adapter below adds explicit library runtime execution, not a model/UI workflow. See the [approval handoff](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted) for evidence and limits.
- The core-only parked Write lifecycle exposes trusted-local `approve_parked_approval(exact_request)` and explicit `start_parked_effect(exact_request)`. Approval leaves the run in `waiting_approval`, including across restart; only an explicit start can win a non-Clone `ParkedDispatch`, transition the run to `running`, and consume root/child admission. It remains a distinct receipt from `ApprovedDispatch`. The host can point-check `parked_dispatch_live`; successful completion records fixed `{"ok":true}` under the original provider call ID before deferred mail, while started failures remain unknown and require explicit fenced closure/reconciliation. No automatic dispatch or replay occurs. A trusted-host typed mapping/revalidation API and library-only `write_parked` integration are present; the latter preserves receipt type, checks persisted proposal mapping and live/file state, and connects successful writes to the exact result-pair lifecycle. The new concrete `ApprovedFileWriteHost` adapter can also execute real writes through the explicit trusted-library runtime API; it has its own passing validation and independent integration review. See the [approval handoff](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted) and [adapter details](docs/research/approved-effects.md#concrete-library-only-approved-write-runtime-adapter-2026-10-16). The standalone `review-file-edit APPROVAL_ID` CLI command can privately review and approve/deny one persisted typed request, but never executes or schedules it; same-user stdin is trusted, not proof of physical presence. The TUI still only labels the state. There is no product model-facing Write offer, CLI write/dispatch command, or process executor; only an explicit library runtime can opt into a grant-filtered Write proposal definition.
- Durable child-completion notifications and user request/reply waits.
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

Start at **[STATUS.md](STATUS.md)**. The [roadmap](docs/ROADMAP.md) contains **30 implementation tickets** from foundation → MVP → self-hosting → full extension surface. The Wasmtime/Rig gates, invocation ledger and provider adapter now pass. Confined Linux reads are integrated through a partial, opt-in host; the TUI has an explicit single-scope `--read-workspace` flag, while default TUI/demo remain tools-disabled. DMI-008's documented Linux read-only acceptance and independent review pass. DMI-010's exact-operation approval, typed preflight and Linux library-only writer are present; the base writer's checks and fresh independent review apply to that library capability only. Its ordinary atomic-save/no-strict-CAS contract and platform/target limits remain. The current parked lifecycle and inert typed mapping/revalidation have separately recorded parent checks and CLEAN reviews, scoped in the [approval handoff](docs/research/approved-effects.md#trusted-host-typed-file-edit-proposal-mapping-inert-dmi-010-increment). The library-only `write_parked` connection joins the parked receipt to the writer/result lifecycle and has a separate accepted validation/review checkpoint; see the [approval handoff](docs/research/approved-effects.md#library-only-parked-writer-connection--2026-10-15-accepted). The historical schema-9 park/deny/interrupted-closure checkpoint remains accepted; private request bytes stay outside provider context while the original model proposal remains ordinary conversation context. The bounded host-neutral runtime contract supplies explicit exact-request dispatch while retaining worker capacity/Store ownership through cancellation and shutdown drain, with no automatic replay. The standalone `review-file-edit APPROVAL_ID` owner decision command reviews/approves/denies persisted requests but does not execute or schedule them. A concrete `ApprovedFileWriteHost` now enables actual Linux writes for explicit trusted library callers; parent validation and independent integration review pass. The library-only registered-startup helper and exact-grant Write proposal advertisement are now present; current product Read startup uses the helper with Write omitted. Offline owner Write-grant inspection/configuration remains distinct from runtime opt-in. A test-only subprocess fixture now covers real CLI effects discovery/private review and inert pending/approved reopen; it does not add a product flag, offer, or dispatch. See [`write_review_handoff.rs`](crates/demi-cli/tests/write_review_handoff.rs) and the [current STATUS evidence](STATUS.md#subprocess-write-review-handoff). The new bounded owner `close-approval-call` command wraps core closure for interrupted parked-approval pairs; parent validation and independent Sol xhigh CLEAN review pass. `Runtime::start_write_dispatch` provides the provider-free library path for exact owner dispatch without unrelated ready-provider scheduling; it does not itself complete product activation. The test-only subprocess acceptance is accepted at **334 workspace / 156 core MSRV tests** with independent Sol xhigh **CLEAN** review (two reviews / one review-fix round); see the [matrix](docs/research/approved-effects.md#offline-subprocess-write-acceptance-dmi-010). Next is final product startup/Write activation wiring and its own independent review before enablement; there is no product `--write-workspace` flag, offer, or dispatch. See the [ordered operational gate](docs/research/approved-effects.md#offline-write-workspace-grants-2026-10-16). Process argv/cwd/environment/output/deadline/cancellation remains later and separately consented. Authorized delegation, standalone workspace registration/grant/revoke configuration, per-agent grant inspection, and trusted core closure API remain available; the CLI closure path does not enable Write or execute effects. See the [read-tool details](docs/research/read-tools.md) for policy and limitations. Spike workspaces under `spikes/` have separate lockfiles; test them on Rust 1.96.1. Test kernel compatibility with `cargo +1.89.0 test -p demi-core --locked`.

- [Architecture](docs/ARCHITECTURE.md) · [ADRs](docs/decisions/README.md)
- [Security and trust model](docs/SECURITY.md)
- [Current core contract](docs/BOOTSTRAP-CONTRACT.md)
- [Pi extension requirements](docs/research/extension-requirements.md)
- [Contributor/agent instructions](AGENTS.md)

Development uses Jujutsu. Licensing and distribution terms remain an owner decision before public release.
