# Local frontend command, snapshot and replay contract (DMI-014)

**Current in-process contract, not target public CLI.** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) replaces public scheduler/admin/search/repair workflows with a conversation-first TUI, not the durable acceptance/replay/provenance invariants below. Internal task/control/search APIs may remain; foreground conversation must not await an entire worker task. Target ordinary native access is inherited by workers independently of the emissary palette and does not broaden this Client to authenticated RPC, guests, extensions or MCP. Reopen paused, without auto-scheduling; preserve known outcomes/ordering and old uncertainty through harness-owned repair and new linked explicit user retries, never blind replay. Branch navigation/automatic source-bound compaction remain replacement work, not delivered by this API. DMI-031–042/rebaselined DMI-015 track that work; historical evidence stays scoped.

Accepted bounded DMI-014 contract: the merged DMI-012/013/014 integration (`uqtozrup`, against `ff0eefbe`) received fresh independent Sol xhigh exact CLEAN in round 1 with zero integration fixes. Parent-observed combined validation passes at 425 workspace / 189 core MSRV tests plus fmt, strict Clippy, build and Unix PTY. This is an in-process local contract, not an authenticated RPC implementation, new scheduler, event-sourced projection rebuild, or semantic UI framework.

## Authority and commands

`demi_core::client` contains only host-neutral Rust/Serde types. Trusted native
startup holding `Store` mints `Store::local_client()`. That opaque local-owner
capability can inspect/control the selected database and create roots.
`Client::for_root(root_id)` attenuates it to one existing root and descendants.
A scoped capability cannot create another root, broaden itself, inspect another
root's snapshot/search/events/list, or mutate another root. There is no public
constructor from serialized principal fields and no Store/RunAuthority getter.
A future transport must authenticate before selecting a capability; IDs,
same-root checks, and possession of a model payload are not authentication.
Trusted native code retaining Store remains outside this boundary.

`ClientCommand` covers create/spawn/send/steer/cancel/retry/typed task submission.
Send is owner input; it has no source/actor field. Agent mail is a different,
runtime-authorized operation. Authorization and deduplication execute on the
SQLite worker before application. Repeated equal command keys return the
original `Acceptance`; different content under that key fails. Keys are bounded
to 128 bytes and namespaced by contract version and capability scope (local
owner versus exact root), **not connection identity**. Competing clients with the
same scope share keys. Switching from owner to root scope changes that namespace;
retain the same scope/key when recovering a lost response. Command denials from
scope checking do not emit into the denied root. Application-level quota denials
retain the existing kernel audit behavior.

`Acceptance { schema_version, command_id, agent_id, cursor }` means durable
acceptance, not provider/tool completion or successful external effects. Never
retry an ambiguous external effect based on a missing frontend response.
Existing trusted Store command and operator/effect APIs remain compatible; this
contract does not grant frontend approval, reconciliation, dispatch or policy
administration merely by adding a command variant.

`ModelControl` describes `spawn_agent`, `await_agent`, `message_agent`, and
`request_input` proposal data. The **actual** control dispatcher decodes these
variants and retains its existing task-attempt, grants, routing, quotas,
one-time wait/result and nontriggering-mail checks. Provider compatibility extra
fields (including `actor_id`) are ignored, never treated as authority. Explicit
await task epoch/attempt must both be valid integers. Frontend clients have no
model-dispatch endpoint: the trusted runtime still needs the opaque
Store/run/generation-bound `RunAuthority` plus a genuinely started provider
invocation. Typed proposal data alone cannot execute an operation.

## Atomic snapshots and durable replay

`Client::snapshot(agent_id)` returns `ClientSnapshot` containing the selected
transcript/pending mailbox, authorized agent list, schema version, event cursor
and retention floor. These reads occur in one SQLite-worker transaction.
`Client::agents` and root-scoped literal `search` use the same capability checks.
Even an empty/zero-limit search must authorize its requested root. The integrated
API also exposes `Client::search_page(SearchRequest)`, with root/optional-agent
scope, literal Unicode phrase matching, bounded keyset pages and a stable append
watermark; the SQLite worker enforces the opaque client scope before returning
results, including for empty queries. Snapshot history remains complete and
unpaginated. Explicit manual context summaries are a separate DMI-012 projection;
search does not select them.

`Cursor(i64)` is a nonnegative **database-global position**, not a visible event
count. Persist it alongside the database identity and capability scope. Cursors
are not portable between databases or scopes; ahead-of-head cursors fail rather
than silently skipping future work. Scope filtering can produce numeric gaps and
reveals the database-global high-water mark, but never another root's payload.

`replay(after, limit)` reads strictly after the cursor. A batch contains at most
128 envelopes; invalid/zero limits fail rather than creating an empty-page loop.
`EventBatch` includes `cursor`, `has_more`, `head`, `retention_floor` and schema
version. Filtering happens before the page limit. With more visible events,
`cursor` is the last returned event. When caught up it advances to the captured
global head, safely skipping invisible events. The read and head capture share
the same worker transaction. New writes have later positions and appear in the
next replay. Consume **the entire batch** before saving its cursor.

`Client::follow(after, limit)` is a pull-based `EventFollower::next_batch`, polling
at 100 ms while idle and immediately reading the next page while behind. There
is no subscriber task, unbounded queue, broadcast-start window, or consumer
acknowledgment blocking a DB writer. At most one bounded replay page is returned
per call; an unread follower retains only its client/cursor. Dropping/cancelling
a follow read causes no mutations. Resume from the last fully processed saved
cursor. Crash between processing and saving can replay an unacknowledged batch;
this is not exactly-once client-side processing. Reusing returned batch cursors
produces no replay duplicates or missing authorized events.

To bootstrap: fetch the atomic snapshot, render it, then follow **after its
cursor**. Every concurrent transition is either represented in the snapshot or
in replay, even if all intervening writes finish before follow is constructed.
A full later atomic snapshot can replace intermediate replay pages when the
frontend only needs current materialized state (as the TUI does).

There is no event-pruning API. `retention_floor` is currently **0**, and all
nonnegative positions through head remain resumable across reopen. Direct SQL
pruning/corruption is unsupported. Introducing retention requires a new explicit
floor/checkpoint protocol; it cannot silently preserve this zero-floor claim.
No migration, schema bump, dependency or lockfile change was needed: envelopes
wrap existing durable rows, including pre-client commands.

## Envelope provenance and final state

`EventEnvelope` version 1 carries cursor, agent ID, optional verified run ID,
kind, payload and an evidence-based `EventOrigin`:

- `RecordedCommand`: the exact event is referenced by a durable commands row.
- `RecordedRun`: the event producer's actual run/invocation/control identity
  resolves to a matching durable record with historical ordering evidence,
  without a commands-row reference for this event.
- `Kernel`: no more specific initiator evidence exists in that event row.

These are correlations, **not authenticated owner/model/provider principals**.
Command-origin events can also contain a verified run correlation. Run IDs are
never guessed from an ID prefix, event name alone, or the agent's current/latest
run. Event kinds constrain which fields actually name which record family;
a same-spelled field or matching string is not itself a foreign identity.
Explicit run references require the recorded actor (or named child for
`child_completed`) and a claim no later than the event. Invocation lifecycle
references require the same agent and an intent/approval-creation event no later
than the event; they never fall through to unrelated control-call IDs.
Control correlations require the corresponding operation; spawn receipts must
name the actual child. An awaited-child delivery additionally requires matching
child/task epoch/attempt and a matching `control_dispatched` event **before** the
delivery. A later control, even an await returning the same historical task
result, cannot establish that earlier relationship.

Coding-batch waits historically reuse the child ID as `call_id`; it is not a
model-control identity. Their ambiguous completion envelopes remain `None`/
`Kernel`, including after a later genuine request-input or same-task await uses
that exact call ID and after reopen. Native-call IDs likewise do not become
control identities. Some other historical/internal events cannot identify the
initiating actor or run; `None`/`Kernel` preserves that limitation instead of
fabricating authority. This is read-time evidence checking, not a migration or
new actor/authentication field.
Payloads/kinds are existing audit data; version 1 does not claim projections can
be rebuilt from the event stream. In particular final text is retrieved from a
snapshot after observing a durable transition, not reconstructed from progress.

`TransientProgress`/`ProgressUpdate` are explicitly separate, cursor-free coarse
telemetry. `Client::subscribe_progress(&Runtime)` verifies the same Store and
filters records by actual root/run before returning them. Runtime's existing
32-slot broadcast is nonblocking; lag is explicit, and lag may include unrelated
root traffic. Dropped telemetry is not replayable. Final transcripts and tool
results remain recoverable through snapshots/durable transitions without any
progress delivery. This introduces no provider SDK type at the client boundary.

## Real adapters and evidence

The TUI bootstraps a local owner, finds/creates its root through typed submission,
then uses a root-scoped Client for navigation, atomic list/snapshot refresh,
commands and bounded durable replay on its existing 200 ms timer. A full atomic
snapshot subsumes any replay backlog; no projection framework or extra task was
added. CLI agents/transcript/search and scripted demo also consume Client;
explicit owner recovery/approval/effect commands retain their trusted Store paths.

`crates/demi-core/tests/client.rs` exercises independent fake clients, all scope
denials, competing equal/changed keys, quotas, racing writes with atomic
snapshot/delayed follow, bounded slow/cancelled readers, filtered high-water
advancement, reconnect and reopen, legacy envelope stability, verified run
provenance, actual typed model-control dispatch, one-time awaited-child result
and wake, answered input, denied cross-root mail, progress scope/lag and durable
final-state recovery. The review regression reproduces the exact cursor-7 batch
collision through public APIs, compares serialized historical envelope bytes
before/after both later control operations and reopen, and retains positive
spawn/await/input provenance assertions. A private real-schema fixture covers
unknown/mixed-family fields, later run/invocation creation, a same-task await
recorded after delivery even when its run was claimed earlier, and wrong-agent
run references. Existing delegation suites retain wrong-Store/stale
RunAuthority, grant, retry, recursion, mailbox and quota coverage. A TUI adapter
fixture drives actual scoped submission/snapshot/replay after missed progress.
PTY smoke exercises the real terminal and recovery path.

Candidate-local validation totals remain in the ticket's historical review-fix record. The parent-observed combined Linux integration passes Rust 1.96.1 fmt, strict workspace Clippy, **425 locked workspace tests**, build and Unix PTY; Rust 1.89.0 `demi-core` passes **189 tests**. Parent added a Client search-page authorization regression and a runtime/client summary-selection plus event-replay regression. No integration failures were observed. Parent also passed 20 default-parallel repetitions each of five focused binaries (100 suite runs / 1,280 checks). Worker-reported repeated evidence is 20 runs of 12 focused suites (**2,660 checks**), distinct from parent-observed full validation and repeats. Each candidate received exact Sol xhigh CLEAN in round 2 after one fix round; the merged integration separately received exact Sol xhigh CLEAN in round 1 with zero integration fixes. No live provider, real credentials, external service or user database was used. macOS execution is not claimed by Linux tests. Filesystem capability gaps remain fail-closed and independent of this client contract.
