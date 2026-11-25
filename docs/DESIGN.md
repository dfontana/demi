# Demi design

How Demi works, as built. External facts and evidence: [REFERENCE](REFERENCE.md). What Demi won't do: [SCOPE](SCOPE.md). Milestones, backlog, open gaps and risks: [ROADMAP](ROADMAP.md). Owner questions: [OPEN-QUESTIONS](OPEN-QUESTIONS.md). Current state: [STATUS](../STATUS.md). "(owner)" marks an owner decision that constrains the design.

1 Decision · 2 Product · 3 Architecture · 4 Process model · 5 Daemon API · 6 Adapters · 7 Normalized vocabulary · 8 Attach · 9 Workspaces · 10 Capabilities · 11 Dispatch · 12 TUI

## 1. Decision

1. Demi never runs an agent loop, calls a model provider, implements tools, or manages context or compaction. Harnesses do: Pi now, Claude Code next, ACP agents later.
2. Demi is a per-user daemon `demid` that owns headless harness I/O (UI disconnects do not stop work; daemon restarts interrupt headless launches), with a registry, adapters that normalize each harness into one ACP-shaped vocabulary, jj workspaces, dispatch tools for director agents (the Pi extension `demi-bridge`), and a TUI.
3. Attach is a single-writer lease handoff to the harness's own TUI under zmx (§8).
4. Harness session files are the source of truth. Demi never replays work; an interrupted turn resumes only on request (§4).
5. **Stack:** one Rust multicall binary (tokio, ratatui, rusqlite, nix) plus a thin TypeScript `demi-bridge` (Pi extensions must be TS) whose types are generated from the Rust protocol's JSON Schema. No vendored code (owner): `demi-render` uses exact-pinned crates ([REFERENCE › Crates and libraries](REFERENCE.md#crates-and-libraries)); highlighting is pure-Rust `fancy` (owner); `tui-markdown` is the only markdown renderer (owner). The input editor is built on `helix-core`.
6. **Linux and macOS equally first-class**; no hand-written OS-specific code paths: cross-Unix crates (`nix`, `notify-rust`, `arboard`) and one path convention (§4). An OS branch that seems unavoidable goes to the owner.
7. No sandbox: agents run with the owner's OS authority; workspaces are for merge hygiene, not security. Personal use only (owner): never distributed as a way to route other people's subscription credentials.

**Why.** Pi RPC and Claude Code stream-json already expose the control Demi needs and resume their sessions in their own TUIs. Rust gives one binary (no Node on remote or Claude-only hosts), official ACP/MCP crates and Helix's editing engine.

**Rejected:** building Demi's own harness; adopting an orchestrator (Claude Squad, agent-of-empires, Paseo, Conductor, cmux: tmux/desktop-centric, screen-scraped status, no jj or MCP scoping); hosting real TUIs and screen-scraping; ACP as the only adapter (no steering, weak Pi adapter); growing `/vibe` inside Pi (its semantics are ported instead, §11); all-TS on pi-tui; a TS TUI over a Rust daemon; Claude `--bg` as backend (can't combine with stream-json).

**Costs.** Demi is coupled to changing wire protocols (mitigated by tolerant decoding, fixtures and snapshot tests), has no live co-attach, and pays a harness process per running agent: idle RSS about 165 MiB for Pi with the owner's extensions (106 MiB with `--no-extensions`) and about 255 MiB for Claude (S3, S4), mitigated by parking.

## 2. Product

**One terminal to direct many coding agents.** You talk to a director agent. Demi provisions a linked jj workspace for each project lead and places its workers in that workspace or independent linked workspaces at dispatch. Agents keep running after you close the terminal. Demi shows each agent's progress, context and cost, gathers questions into one inbox, lets you steer any agent without stopping it, and hands you the real harness TUI when you want to drive one.

**Workflows** (the owner's; user-journey reviews walk these)
1. **Direct.** `demi` opens the director (a Pi session with Demi's dispatch tools). It dispatches a shared read-only scout and isolated implementers. Results come back to it by themselves.
2. **Watch.** The agent tree shows status, context %, cost, nesting and diffstat; selecting an agent streams its transcript.
3. **Answer.** Questions go to the worker's parent and into your inbox. Answer there, or have the director answer.
4. **Steer.** Type into any agent: a busy agent gets it at its next step (steer) or after the turn (follow-up). `ctrl+c` interrupts. Compact or change model/thinking without attaching.
5. **Jump in.** `space a` waits for the agent to settle (or interrupts it) and runs `pi --session …` inside zmx. Quit or detach to return; the agent goes back under headless control.
6. **Review.** The original lead folds subordinate work into its own linear lineage, removes disposable agents and workspaces, and publishes a pinned review round. The owner reviews and lands, or sends feedback to that same lead. Only the owner lands into trunk.
7. **Leave.** Agents keep working under the daemon; idle workers auto-park.

## 3. Architecture

```
 you ── demi (TUI) ─┐
        demi <cmd> ─┤
 director ─ demi-bridge (Pi ext, TS) ─┴─ JSON-RPC, unix socket ─ demid ─ registry (rusqlite)
                                                                   │ adapters: pi
                                                                   │ workspaces: jj
                                                                   │ stdio + ordered journal
                                                                   ├───────────── pi --mode rpc
                                                                   └── lifeline ─ private writer guard
```

| Crate | Owns | Depends on |
|---|---|---|
| `demi-protocol` | pinned ACP schema types (re-exported as `acp`); daemon API types, `SpawnSpec`, the transcript reducer; serde + schemars | no Demi crate |
| `demi-adapters` | `pi/`: pure codec, driver, launch validation, embedded bridge install; the tool classification table | protocol |
| `demi-it` | test-only multicall binary with a strict Pi RPC peer; daemon, CLI, attach and PTY end-to-end tests | demi (dev: protocol) |
| `demi-daemon` | harness stdio and journal, writer fencing, registry, router, attach lease, workspaces, history/retention, capacity/FIFO, results, request routing, idle parking, notifications | protocol, adapters |
| `demi-render` | items → ratatui lines: markdown, highlighting, diffs, dense tool rows, hit-testing, Mermaid, kitty image placeholders; the shared static palette (`theme`) | protocol; never tokio or crossterm |
| `demi-tui` | app: tree, transcript, inbox, overlays, attach gestures; private Helix-behaviour editor, keymap, modes, layout and drawing | protocol, render, `helix-core`, `helix-stdx`, crossterm, ratatui |
| `demi` | multicall binary: TUI, CLI, `daemon`, private writer helpers | daemon, protocol, tui |
| `bridge/` (TS) | thin Pi extension: JSON-RPC client (`node:net`), generated protocol types, native tools, routed-question pushes, director/worker prompt sections. Embedded and installed by `demi-adapters` | Pi extension API |
| `fixtures/` | recorded sessions `fixtures/<harness>/<scenario>.jsonl`; golden envelope bytes | — |

**Rules**
- Only `demi-adapters` knows harness wire formats. `demi-daemon` drives harnesses only through `demi_adapters::driver::{Harness, Driver}` (§6); it uses Pi as its only harness and advertises the `attach.pi.zmx` capability. Render and TUI code see only `demi-protocol` types. No crate depends on a model-provider SDK.
- `demi-render::theme` owns the palette. The private editor in `demi-tui` uses those shared semantic roles and accepts only the caller-specific border style.
- Decode tolerantly: unknown records become `raw` events and never crash. Rerun codec fixtures on every harness version bump. Never refuse or warn about untested versions (owner).
- Harness session files are the truth; Demi never edits them. The registry is rebuildable metadata.
- One writer per session: the attach lease, the flock `shim.lock` (name retained for cutover), and durable generation-specific proof (§4, §8). No automatic replay or resume.
- Persist intent before external work (the agent row before launch, the workspace row before `jj workspace add`) and reconcile on daemon start. Logs supply display history, not execution recovery. Add crash-window machinery only for an observed failure (owner).
- Every jj command Demi runs sets `--config snapshot.auto-update-stale=false`. Never delete a directory Demi didn't create.

**Release profile:** strip symbols, fat LTO, one codegen unit; keep `opt-level = 3` and `panic = "unwind"` (task-local panic handling must not abort the daemon). Size evidence: [REFERENCE › Release profile](REFERENCE.md#release-profile-2026-11-07-linux). Stripped backtraces lose symbols; use a dev build or `profile.release.strip = "none"` to diagnose.

## 4. Process model

**`demid`** is the only stateful coordinator: registry, adapters, harness stdio and journal, stats polling, routing and delivery. No UI. One per user per host (`demid.lock` plus the socket, §5 Start race). The first client detaches it with `setsid` before exec, stdin closed and logs redirected. Disconnecting the TUI or terminal does not stop it; there is no guarantee across logout, service-scope teardown or reboot.

| Concern | Behaviour |
|---|---|
| Start authority | A private process guard holds the same open flock description as demid acquired on `shim.lock`. Demid durably records the may-start generation before granting it GO, closes its own copy without unlocking, and waits for Pi exec readiness (guard exec is not sufficient). No per-agent socket or reconnect protocol. |
| Cleanup authority | The guard is outside Pi's process group. On lifeline EOF it gives stdin EOF a short chance, then uses TERM and KILL as needed. The guard observes leader exit before reap, performs its final group cleanup while the ID is reserved, and reaps once. It writes exact-generation proof (no spawn or reaped) before unlocking. An unproved generation blocks another writer or workspace destruction even if flock is free. It does not manage descendants that leave the group. |
| Direct pipes | demid owns stdin, stdout and stderr. Bounded LF framing and stderr tail; no TUI subscriber can backpressure harness I/O. Output drain and writer proof are separate conditions. |
| Journal | Same `events.<launch>.log` format: `<seq>\t<o\|i\|t\|x>\t<unix ms>\t<payload>`, seq from 1. `o` is stdout, `i` is stdin recorded before writing, `t` is a deadline time mark, `x` is an oversized stdout line's byte count and first 1 KiB. The limit is 8 MiB. Old logs are queryable and torn tails are ignored. A host crash can lose the journal tail; it is not used to recover execution. |

`<runtime>` is `/tmp/demi-$UID` on both OSes (0700, owner-checked; never `$TMPDIR`, too long on macOS).

**Cutover.** Shut down the old service and all of its writers before moving from the shim architecture. There is no rolling adoption. Legacy launch rows and historical artifacts remain readable.

**Filesystem.** Paths come from `etcetera`'s XDG strategy on both OSes, never `~/Library`.

```
<runtime>/demid.sock, demid.lock, start.lock
<runtime>/zmx/                                          Demi's own ZMX_DIR (§8)
~/.local/state/demi/
  demi.db  demid.log                                    registry (SQLite, WAL); daemon log
  agents/<agent-id>/
    shim.lock                                           shared session-writer lock (historical name)
    writer.may-start  writer.<generation>.proof         writer fence and exact-generation proof
    events.<n>.log  stderr.<n>.log  exit.<n>.json       per launch n
    launch.<n>.json                                     argv, env keys (no values), cwd
    attach.<lease>.authority  attach.<lease>.exit        per attach lease (§8)
~/.local/share/demi/director/                           global director cwd; no workspace (owner)
~/.local/share/demi/pi-sessions/<agent-id>/             Pi --session-dir; never deleted
~/.local/share/demi/bridge/<sha256>/                    embedded bridge sources from bridge/src/ (0600, dir 0700)
~/.local/share/demi/workspaces/<repo-slug>/<ws-id>/     isolated workspaces
~/.cache/demi/ws/<ws-id>/                               workspace DEMI_CACHE_DIR (0700); deleted with --delete-dir
~/.cache/demi/repo/<repo-slug>/                         shared-mode DEMI_CACHE_DIR per jj workspace root; never deleted
```

The Pi adapter embeds the bridge sources, hashes names and contents with SHA-256, and installs them atomically (existing files must be byte-identical); every source is verified before argv construction, and a failure names the path. Old installs remain. This is Demi's app data, not a Pi resource install: `~/.pi` and plain Pi are untouched.

**Cache directories.** Every launch (headless, relaunch, attach) gets `DEMI_CACHE_DIR`, a directory outside any working copy, created 0700 at launch:
- a registered member of a Demi workspace: `$XDG_CACHE_HOME/demi/ws/<workspace id>`, shared by that workspace's agents; cwd alone does not grant membership;
- any other agent whose cwd is in a jj workspace: `$XDG_CACHE_HOME/demi/repo/<slug of that jj workspace root>`;
- the director, or an agent outside jj: none, and an inherited `DEMI_CACHE_DIR` is removed.

`[launch.env]` builds tool variables from it (§10). **Limit:** each isolated Rust worker with `CARGO_TARGET_DIR = "{cache}/target"` builds a full target, kept until `forget --delete-dir`; per-repo caches grow until the owner deletes them.

**Lifecycles**
- **Spawn.** Resolve and persist fixed placement (§9); an invalid placement or base refuses dispatch. Admission is serialized across dispatch, resume, send-to-relaunch and dormant attach. A queued agent has a registry intent but no new directory or process. Once admitted: reserve `starting`, drop the intent, then (1) provision if necessary and verify the workspace; (2) write `launch.<n>.json` and the launch row; (3) start Pi under a writer guard with `Harness::argv` plus identity env (§5) and wait for exec readiness; (4) send the task; (5) `running`. A provisioning or launch failure after admission is shown as `failed` with a reason in `demi ls`, the TUI and `demid.log`. A subsequent launch does not choose a different workspace. Launches inherit the daemon's environment except for explicit overrides. A missing Pi session file (none until the first prompt's user message) reads as an empty transcript.
- **Daemon restart.** Graceful shutdown freezes admissions and new writer starts, preserves the prior run state, and gives current guards a deadline to drain and reap. A new daemon does not adopt headless pipes or repeat commands. A previous running launch becomes `interrupted` even if cleanup exited zero; proved stop intents and known no-spawn failures keep their classifications. Observed mid-turn status wins when classifying an interrupted run. With no observed mid-turn status, a persisted pending-prompt marker means Pi may have consumed the prompt; it takes precedence over `starting` so explicit resume sends a continuation, not the original input. Dead requests expire, and query-only history does not create results or requests. Existing FIFO `queued` intents still drain after reconciliation. A stable zmx attach stays up; an interrupted release or resume handoff fails rather than rerunning it.
- **Exit classification.** During ordinary operation an unrequested exit 0 is `exited`; non-zero exits or signals are `Interrupted{reason}`, with up to 20 non-empty lines from the last 16 KiB of stderr. Proved cleanup completes a requested park or kill. Missing writer proof is not a clean exit. Pi extension startup errors show in the stderr tail; a bridge install or verify failure fails the agent before spawn.
- **Resume** (`demi resume`, or **Resume all**: `--all`, TUI `space ctrl+r`; never automatic, never replaying a command). Resume all selects only interrupted and rate-limit-stopped agents, not ordinary stopped or parked agents (owner):
  1. Relaunch headless on the agent's `SessionRef`. Resume all goes directors first, then by recent activity, and reports refusals; workers respect capacity.
  2. If the agent was **mid-turn** (thinking, tool, compacting, retrying or waiting on input), send: *"Demi: your previous turn was interrupted ({reason}, {time}); this was not a rejection of your last action. Re-check the current state (files, workspace, running processes) before repeating any side effect, then continue the task."* `{reason}` is "its process ended: <first reason line>" (rate limit: "the previous turn stopped on a rate limit"). An open request becomes `expired`, so the agent asks again.
  3. Otherwise only relaunch.

  `send` to an interrupted mid-turn or rate-limit-stopped agent prepends the same message. Rate-limit stops survive daemon restart and never resume or queue by themselves. While the old process is stopping, resume and send refuse (`the agent is stopping`). Stopping a queued agent cancels its intent (park → `parked`, kill → `Stopped{User}`); resuming a never-launched dispatch prepares its workspace and sends its task. Kill on a parked agent marks it stopped; other stops of non-running agents change nothing.
- **Park** (`demi stop`, TUI `space s`): settle or interrupt, cancel open requests, close stdin; the guard reaps the child; the agent stays on its `SessionRef`. The next send or delivery relaunches it through admission. Directors can't be parked (attach release stops them). **Auto-park:** `[park] idle_minutes` (default 20) parks a worker continuously eligible that long with a fresh harness-confirmed idle sample; busy or queued harness work, open requests, outstanding receipts, attach leases, pending results or routes, disconnection and control activity block it or reset the clock, and registry errors fail closed. Idle time resets on daemon restart; the intent persists before the harness closes. **Kill** (`stop --kill`, TUI `space x` + `y`) ends `Stopped{User}`.
- **Actor state.** An admitted launch stages its accepted prompts in order ahead of the bounded stdin writer; a full pipe delays them rather than dropping them. Staging belongs to the current launch and is not an input spool replayed on daemon restart. Waiters live in memory: `Receipts` (answer, delivery, queue-clear and control waiters) and `AttachState` (lease, attach replies, stdin-close flag, hydration wait). When the harness exits, delivery waiters drop, answer waiters fail and queue-clear waiters get an empty result.
- **Readiness guards.** Before a new turn (workspace preparation, a stale note): status idle or rate-limited, no awaiting input or pending prompt/slash preflight, and no busy driver or open requests. After a record (diffstat, park completion): the same statuses and no open requests. Attach and auto-park have stricter guards.

## 5. Daemon API

**Transport.** JSON-RPC 2.0, LF-delimited, over `<runtime>/demid.sock`. Same user, same host: socket mode plus a peer-uid check, no authentication. The first call is `hello{client, protocolVersion, agentId?}` → `DaemonInfo{daemonVersion, protocolVersion, capabilities, notificationSettings}`. A TUI hello carries a transient `desktopEnvironment` (the first TUI's is used for notifications); `tui.presence{visible, focusedAgentId?}` reports focus, scoped to the connection and never persisted. A successful `hello.agentId` fixes the connection's caller identity: the bridge sends `hello{client:"bridge", protocolVersion:7, agentId}` from Pi's `session_start`; a nested `demi` CLI sends it only when it inherited Demi's matching socket and agent env. Calls cannot override it through `SpawnSpec.parentId` or `SendParams.origin`. The bridge reconnects with backoff.

**Shared contracts.** `demi_protocol::daemon::method` is the one catalogue of served methods (wire names, param and result types). The `codegen` feature (tests only) exports `schema/demi-protocol.schema.json` and `bridge/src/protocol.ts` from one schema value covering `BRIDGE_METHODS`, `BRIDGE_NOTIFICATIONS` (`lagged`, `bridge.claim`) and the types they reach; add a method to `BRIDGE_METHODS` before the bridge calls it. `cargo test --workspace` checks both snapshots; `DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --test codegen` regenerates them. The bridge's `call(method, ...params)` infers the result type and can't call other methods; it ignores unknown or malformed pushes (no runtime schema validation). Schemas describe tolerant reader forms, not exact output. The CLI and TUI share typed calls in `crates/demi/src/client/api.rs`; the transport owns deadlines and never replays a failed call. Error codes: `REFUSED` 1, `VERSION` 2, and for `attach.release` 3 no active lease, 4 too late, 5 session lock held, 6 zmx session live.

Served (protocol 7; coordinated upgrade, no v6 fallback):
```
hello(client, protocolVersion, agentId?) -> DaemonInfo
tui.presence(visible, focusedAgentId?)
daemon.status() -> {agents, running, pid, uptimeMs}
daemon.shutdown()                                     // stops headless work; accepted before hello
director.ensure() -> {id, name}                       // owner; idempotent primary director
director.new() -> {id, name}                          // owner; replaces only the primary session (§11)
director.create(name, task?) -> {id, name}            // owner or director bridge; independent root, advertised by director.threads.v1
agents.list() -> [AgentRow]    agents.get(id) -> {row, requests}
agents.resolve(agent) -> AgentRow                     // name, else unique id prefix
agents.spawn(SpawnSpec) -> {id, name}                 // starting or queued; workers only
agents.send(id, text, mode: auto|steer|follow_up) -> sent|relaunched|queued   // auto: steer if busy, else new turn
agents.interrupt(id) -> {cleared: [text]}             // §6 Interrupt
agents.dequeue(id) -> {cleared: [text]}               // owner only; return owner texts and requeue others without interrupting
agents.stop(id, mode: park|kill)    agents.resume(id)
agents.remove(id, workspace: keep|forget|forget_keep_dir) -> {workspaceId, workspacePath, jjWorkspace, workspaceForgotten, keptEdits?}
agents.wait(ids?, timeoutMs? <= 120000) -> {deliveries, ownerMessage, renderedResults}
agents.result(id, full?) -> {id, name, turn, status, text, truncated, error?, usage?, session?, settledAt} | null
agents.commands(id) -> [{name, description?, source, action}]
agents.compact(id, instructions?) -> {tokensBefore?, estimatedTokensAfter?}   // refuses if busy
agents.configure(id, model?, thinking?) -> {model?, thinking?}
agents.models(id) -> {models: [{provider, id, name?}], thinkingLevels, currentModel?, thinking?}
agents.control(id, action) -> {kind, data?}           // stats, name, export, copy
transcript.get(id, before?: {launch, index}, limit?) -> {entries, cursor?, before, unavailableLaunches}
events.subscribe(ids?, since: {id: cursor}) -> {}     // owner; pushes: event, row, row_removed, resync, lagged
requests.list(agentId?, subtree?)    requests.respond(requestId, response)
attach.begin(id, force) -> {leaseId, argv, cwd, env, unsetEnv, zmxSession}
attach.end(id, leaseId) -> status    attach.release(id) -> status
attach.status(id) -> {leaseId, state, zmxSession, startedAt, notice?} | null
workspaces.diff(id) -> String    workspaces.forget(id, deleteDir) -> {path, keptEdits, cacheWarning}
mcp.catalog(cwd) -> [{name, transport: stdio|http|invalid, source}]
bridge.ack(token) -> {}
push to a bridge: bridge.claim{kind: "deliveries" | "requests", token, text}
```

`harness` must be Pi. Spawn `limits` (budgets) are refused. A spawn with no `workspace` resolves per §9. Client env overrides: `DEMI_PI_COMMAND`, `DEMI_ZMX_COMMAND` (JSON argv arrays), `DEMI_RUNTIME_DIR`, `DEMI_RPC_TIMEOUT_MS` (default 30 s; `LONG_REPLIES` in `crates/demi/src/client.rs` lets `attach.begin` wait a day and `agents.compact` 10 minutes).

A `Delivery` is `{id, workerId, workerName, parentId, turn, status, text, truncated, error?, usage?, ownerPrompt?, settledAt}` (`parentId` null for human-parented workers). Turns count settlements from 1; status is `done|error|aborted|rate_limited|interrupted`.

**Agent names (owner).** demid resolves every name the same way (`agents.resolve`): exact name first, else a case-insensitive id prefix. Names are unique; an ambiguous prefix is refused (`<prefix> matches N agents`); no match is `no agent named <x>`. Names are explicit or monotonic `w<n>`; removal frees them.

**Types** (the Rust types are authoritative):
```rust
struct SpawnSpec {
    task: Option<String>,            // None = idle agent (the director)
    name: Option<String>, role: Role,  // Director | Worker
    parent_id: Option<AgentId>,      // demid fills from the caller's identity
    origin: Option<Origin>,          // demid assigns for the initial task
    harness: Option<HarnessId>, model: Option<String>, thinking: Option<String>,
    tools: Option<String>,           // Pi --tools selection
    cwd: PathBuf,
    workspace: Option<WorkspaceReq>, // Isolated{base} | Shared | Join{workspace_id}
    mcp: Option<McpSel>,             // Names(Vec) | Inherit | None (§10)
    env: BTreeMap<String, String>,   // non-secret extras (the bridge's provider environment)
    limits: Option<Limits>,          // refused
    no_queue: bool,                  // refuse instead of queueing
}
struct AgentRow {
    id, name, role, parent_id, depth: u8, harness, model, thinking, cwd, workspace_id,
    lifecycle,  // Queued|Starting|Running|Parked{auto?}|Stopped{RateLimited{resets_at?}|User}|Attached|Exited|Interrupted{reason?}|Failed{message}
    status,     // RunStatus (§7)
    usage, open_requests, last_activity{at, summary}, diffstat{files, added, removed},
    jj_workspace, workspace_stale, workspace_notice,   // §9
    extension_status, widgets,                         // Pi setStatus / setWidget
    queued: Vec<QueuedMessage>,                        // harness queue previews
    held: u32,                                         // §11 Limits
}
```
**Agent environment** (headless and attached): `DEMI_AGENT_ID`, `DEMI_ROLE=director|worker`, `DEMI_PARENT_ID`, `DEMI_DEPTH`, `DEMI_SOCKET`, `DEMI_RUNTIME_DIR`, `DEMI_CACHE_DIR` (§4), and `DEMI_HEADLESS=1` on headless launches only (read only by `demi-bridge`). Values that don't apply are set empty or removed, so inherited ones can't leak. The bridge and an inherited CLI use `DEMI_AGENT_ID` only against the exact Demi socket; demid derives parent and depth from the connection.

**Registry** (`demi-daemon/src/registry.rs`; SQLite, WAL; `meta.schema_version` 1). An unknown version is renamed aside (never deleted) and a fresh database created; no migrations.
```sql
meta(key PK, value)
agents(id PK /*ULID*/, name UNIQUE, role, parent_id, depth, harness, model, cwd, workspace_id, session_ref JSON,
       lifecycle, run_status, last_status_before_interrupt, usage JSON, stop_intent JSON, spec JSON, created_at, updated_at)
admissions(seq INTEGER PK AUTOINCREMENT, agent_id UNIQUE, repo_root, intent JSON /*NULL once admitted*/)  -- durable FIFO
launches(agent_id, n, started_at, last_seq, exit JSON, PK(agent_id, n)) // legacy shim columns kept but ignored
held_prompts(agent_id PK, prompts JSON)              -- messages a stop took out of the queue (§11 Limits)
workspaces(id PK, repo_root, path, vcs, owned, jj_name, base, base_commit, colocated, state, created_at)
workspace_placement(workspace_id PK, source_root, creator_id, project_lead_id)
workspace_stats(workspace_id PK, diffstat JSON)      -- settled diffstat
attach_leases(lease_id PK, agent_id, payload JSON)
requests(id PK, agent_id, launch_n, native_id, payload JSON, state /*open|answering|answered|cancelled|expired*/, created_at)
request_routes(request_id PK, state /*pending|delivered*/)   -- one push to the direct parent
deliveries(id PK, worker_id, parent_id, turn, launch_n, settle_seq, payload JSON, full_text,
           state /*pending|delivered|claimed*/, UNIQUE(worker_id, turn), UNIQUE(worker_id, launch_n, settle_seq))
```
- `stop_intent` is `{"mode":"park"|"kill", "autoPark"?: {idleMinutes, at}}`, persisted so a restarted daemon finishes the stop; a legacy mode string still reads.
- Agent-plus-intent, cancellation and admission changes are transactional. Admitted rows keep only the canonical writer repo.
- The primary director is pinned by ID in `meta` (a single legacy director is adopted; ambiguous legacy state is refused). Replacement atomically demotes only that row, reparents its direct children and persisted delivery destinations, and pins the new primary with its intent. Request routes resolve their recipient through the child's current parent, so they move too. Peer roots and their trees do not change.
- Workspace placement records the exact source and stable creator/project-lead identities separately from display names and current users. `owned` becomes true after a successful, verified create and is checked before deletion. Unknown state or missing placement needed for an operation refuses it; Demi does not reconstruct a project grant from cwd, a reused name or a moving ref.
- `spec` persists resolved launch options and the parsed MCP selection. Retired directors are renamed `director-retired-<id>`.

**Config.** `$XDG_CONFIG_HOME/demi/config.toml`:

| Key | Default | Notes |
|---|---|---|
| `[logs] retention_days` | 30 | 0 = next sweep |
| `[limits] max_depth` | unset (no limit; owner) | 0–255 |
| `[limits] max_running`, `writers_per_repo` | 50, 50 (owner) | positive integers |
| `[rate_limit] patterns` | `429`, `rate limit`, `usage limit`, `quota` | case-insensitive Pi substrings |
| `[park] idle_minutes` | 20 | positive integer |
| `[notify] desktop`, `bell` | true, true | |
| `[notify.ntfy] server_url`, `topic` | absent | both present enables phone push (§12) |
| `[defaults] model`, `thinking`, `tools` (list), `harness`, `workspace` (`isolated`/`shared`/`inherit`), `mcp` | unset | §10 resolution |
| `[director] name`, `exclude_tools` | `director`, empty | §11, §10 |
| `[launch.env]`, `[repos."<abs path>".env]` | empty | §10 |

Malformed TOML or invalid values refuse daemon startup with line, column and TOML's message, never the offending value. Only `[limits]` reloads live: demid re-reads the file when its mtime or length changes (at admission, depth checks and the 2 s queue re-check); an invalid edit keeps the last good limits; the read takes no lock, so an editor's non-atomic write can briefly apply defaults. Everything else applies on daemon restart. Lowering capacity never kills agents.

**History and paging.** `transcript.get` returns the latest 200 coalesced entries by default (`limit` 1–1000), oldest first; `before` is an exclusive `{launch, index}` boundary for the previous page (null when exhausted); `cursor` is the latest replayed event, for snapshot-then-subscribe. A live launch is served from memory; finished launches are reduced from disk on blocking workers, one launch at a time, never executing logged input. Missing or pruned logs are listed in `unavailableLaunches`. `demi show` pages to the start. **Limit:** the working set grows with one launch's size.

**Log retention.** At startup and hourly, `logs.retention_days` prunes finished agents' per-launch `events`, `stderr`, `exit` and `launch` files, aged by exit receipt or last update. A live or unproven writer, active lease or running/starting/queued/attached state protects an agent. Rows stay until removal; unknown files, locks and harness session files are never pruned.

**Removal.** `agents.remove` refuses an unproven writer, held `shim.lock`, an active lease, a starting/running/attached/queued agent, or one with children of any lifecycle ("remove them first"). It prunes launch artifacts and deletes the agent's requests, leases, launches and row. `workspace:keep` (default) leaves the workspace and the CLI suggests `jj workspace forget <jj name>`; a failed workspace whose directory never existed is ignored. `workspace:forget` is the §9 forget with `--delete-dir` and also refuses while any other agent (any lifecycle) uses the workspace; a cache dir it couldn't delete fails the removal (saying the workspace is already forgotten and its directory deleted) and keeps the agent, so a retry finishes the cleanup. `workspace:forget_keep_dir` (TUI) runs the same checks and forget without deleting the directory or cache. `demi remove <agent>… [--forget-workspace]` removes children before parents and joiners before their workspace creator; it never upgrades a last joined user into an owner.

A registered director may explicitly use `agents.remove(workspace: forget)` for its own direct child that created and leads its registered, Demi-owned isolated workspace (owner). The child's recorded parent must be that director, not another root or an intermediate worker. This grants neither workspace retention nor standalone `workspaces.forget`, and all removal and workspace verification checks still apply. It does not trigger cleanup on idle or infer that the project landed. The owner and project-lead cleanup rules are unchanged.

**Several agents per command.** `demi stop`, `interrupt`, `resume`, `remove` and `forget` take several agents, resolved before any runs. Each failure prints `<agent>: not <verb>: <error>`, the rest still run, and the command exits 1 with `N of M agents not <verb>`. `resume --all` follows the same rule.

**Snapshot then subscribe.** Every event carries `agent_id` and a cursor `(launch, seq, idx)` (`idx` numbers the events one log record decodes to). demid makes no events without a log seq: a Pi dialog `timeout` expires at the first record stamped at or after its deadline, and demid appends a journal time mark when none comes, so live and replay agree. `events.subscribe` joins the live broadcast before replying, replays after each cursor from the per-agent ring (last 10k events) or the retained logs, and dedupes against the last sent cursor. A missing log yields `resync{id}`; outbox overflow yields `lagged` and ends the subscription. The TUI subscribes before loading its snapshot and page, never polls, resubscribes from its last cursor on reconnect or `lagged`, and refreshes on `resync` or `Hydrated`.

**Start race and version skew.** A client connects to `demid.sock`; on failure it takes `flock(start.lock)`, re-checks, spawns `demi daemon` (which `setsid`s itself) and waits for the socket. The daemon holds `demid.lock` for life, so a second daemon fails at once; only it unlinks a stale socket. On a protocol mismatch the client offers `demi daemon restart`. It waits for the old daemon lock to be released; active headless work becomes interrupted, while stable interactive attachments remain in zmx.

**Result delivery** (at-least-once). Only a harness settlement (Pi `agent_settled`, never `agent_end`) inserts a row: last finalized assistant text, summed usage, normalized status. `(worker, launch, settle_seq)` makes reprocessing idempotent; `(worker, turn)` numbers settlements across relaunches. Rows persist before `last_seq` advances; replay and hydration have no delivery side effects. Text is capped at 16 KiB on a UTF-8 boundary; `agents.result(full:true)` has the full text and session ref.
- **Wait.** A pending `agents.wait` claims covered workers' results before push. No ids = the caller's descendants (owner: the whole tree); timeout default and maximum 120 000 ms, 0 checks once. An identity-bound wait returns early with `ownerMessage: true` while an owner steer sits in the caller's harness queue (an owner follow-up or typing in attached Pi doesn't end it). Claims are atomic against other waits and pushes; `claimed` commits only after a successful socket write. The bridge's `wait` uses its own identity-bound connection (`cli` hello), closes it on abort, and after a daemon restart re-asks with the remaining time (250 ms backoff doubling to 2 s). **Limit:** a write followed by a client failure looks like receipt.
- **Push.** Otherwise demid pushes everything pending for a parent as one text: its results as `<agent-result id="<worker-id>" name="<worker-name>" turn="<n>" status="…">` blocks (an owner-prompted turn adds `prompted_by="owner" prompt="<excerpt>"`), then its requests as `<agent-request>` blocks (§11), joined by newlines; an `error`/`rate_limited` body ends `error: <message>`. A literal closing tag in any envelope body is written `<\/agent-result` (likewise `<agent-message>`, `<agent-request>`); `fixtures/golden/` pins the bytes demid renders for both headless and attached parents. Pi drains queued follow-ups one per model call, so a burst queued as follow-ups reached the parent one by one (owner: deliver together). A headless parent mid-run, or about to start one (a working or starting status, a running harness, a prompt or push awaiting its receipt, a queued command, an open dialog), therefore gets nothing: rows wait in demid and reach it as one new turn once it is idle or its turn ended in error. A push that races a new run (the parent turned busy between the pump's check and the write) becomes a follow-up. A row is delivered only on a correlated receipt: Pi `started` (idle), or the matching user `message_end` when Pi dequeues the follow-up. A follow-up removed first (interrupt, park, `attach --force`, kill, rate-limit stop) returns the row to pending. A refused push retries that parent with backoff (0.2 s doubling to 2 s). A parked idle parent relaunches only through the FIFO; interrupted, failed and rate-limited parents never auto-resume; human-parented workers get no push. **Limits:** consumption matches exact prompt text; a crash before the delivered mark, or a restart while a raced follow-up sits in Pi's queue, can deliver it twice (the director prompt says to ignore repeats); a parent whose actor wrongly reports a run in progress holds its rows until it settles. `<agent-message>` sends are not joined: they reach a busy recipient as steers, one per model call within its run.
- **Attached parent.** demid never writes an attached session; only an `attached` lease with a live identity-bound bridge receives `bridge.claim`. Each kind has its own reservation, daemon-rendered text and single-use connection-scoped token. The bridge holds claims from `agent_start` through `agent_settled`, then sends one custom message with results first. The idle join window is 25 ms, best effort: pre-run preparation and manual compaction can race delivery. The bridge calls `pi.sendMessage(…, {triggerTurn:true, deliverAs:"followUp"})`. An abort cancels the idle timer and holds pending claims until a later successful settle or lease return; an idle append does not invoke the extension's `message_end`. Only the message's matching `message_end` allows per-token ACKs on that same connection (processing, not persistence or fsync). Disconnect invalidates old tokens, releases unacknowledged reservations, and can reoffer rows with new tokens, possibly regrouped. An already-injected message can't be recalled. Attached worker turns are not result sources.

**Agent reach and attribution.** A coordination rule, not a security boundary.
- The unbound owner CLI/TUI reaches all trees. An identity-bound caller's agent rows, name/id-prefix resolution, transcripts and results are scoped to its own tree, including its ancestors and siblings. It may `send` to its parent and descendants, and `stop`/`interrupt`/`wait`/`remove` only its descendants; no self-targeting for those actions. Configure, compact, control, resume and attach mutations allow self or descendants. Workspace placement and review keep their additional lineage checks. Requests and parent boards keep their narrower membership rules. The primary no longer has implicit reach into a separate human-parented worker tree; the owner can still inspect and control it. The global event stream, TUI presence, dequeue and primary ensure/replace are owner-only. The pre-hello stop/restart path remains available for the owner's protocol-version recovery; this API routing is not a sandbox.
- Creating a peer is a separate permission, not an exception to target reach. It starts a new named root with no parent, creator route or inherited launcher state, optionally with one task. A bridge-created task is labeled as director-provided, not an owner message; the receipt contains only the new id/name. Neither a peer's subsequent turns nor its descendants' questions, results or notices are delivered to the initiating director.
- An agent's send is wrapped `<agent-message from="<sender name>" id="<sender id>">\n<text>\n</agent-message>`; the owner's stays plain. Agent text starting `/` stays unwrapped only when its first word names one of the recipient's runnable non-built-in commands (from the live or last-discovered `agents.commands`). **Limit:** with no discovered list, an extension command is wrapped and reaches the model as text.
- **Owner-prompted results.** A worker run that consumed a human client's message (origin `human`: the owner's send or steer through Demi) settles owner-prompted: its result carries `ownerPrompt`, an excerpt of the latest such message (Demi's prepended resume message or stale-workspace note dropped, whitespace collapsed, at most 200 characters, then `…`), and its envelope says `prompted_by="owner" prompt="…"`, so a parent doesn't take the reply as unprompted. The actor reads the origin from the logged user message, so a replay after restart agrees. Text typed inside an attached Pi has no origin and isn't attributed. **Limit:** origin follows exact prompt text, so a message Pi rewrites (an `input` hook, a skill or template expansion) loses it.
- The wrapped text is the prompt, so queue matching and `origin` work unchanged and a send to a queued agent is stored wrapped. Queue previews show `from <sender>: <body>`; an interrupt returns another agent's queued text to the owner's draft as `[queued by <sender>] <body>`. A relayed message is re-wrapped, not nested.

**Parent-node boards (owner).** The parent and its immediate children use the pull-only `boards.v1` methods `boards.threads`, `boards.thread` and `boards.post`. The owner can inspect a parent's board with `space b`. Posts never send harness messages, wake agents or grant authority. The board survives parking and daemon restart and is deleted when the parent is removed; replacing a director does not transfer its board. See [Message board](MESSAGE-BOARD.md) for wire and lifecycle details.

**Repository boards (owner, candidate).** A director can also use a pull-only board for each local owning jj store in which it has successfully dispatched a verified repo-scoped worker. Other directors must independently qualify for that store. Use `board_read(action: repos)` to discover granted IDs, then `board_read`/`board_post` with `repo_id`; the owner reads via `Space B` or `demi repo-board [repo-id [thread-id]]`. The owner can optionally assign verified repository boards when naming a peer in `Space n` (Tab opens the picker); the default is no associations. Selection grants board membership only and is revalidated and recorded atomically with the new director. No grant by cwd alone, names, remote URL, default peer creation or post-creation manual assignment; no grant to workers, no cross-tree message, event or result delivery. See [qualification, identity and retention](MESSAGE-BOARD.md#repository-board-extension).

**Feature review.** An original project lead publishes a verified managed handoff from its retained workspace. Only the narrow lead-publish method enters the bridge catalogue; the owner reads and records review or approval through the CLI/TUI. Owner-created external reviews are manual, not managed handoffs. Review records survive agent/workspace removal; every round pins a full jj base and tip, not a moving alias. Managed checks establish placement, cleanup and lineage at publication, not that every subordinate edit was folded or that tests passed. Hunk remains an external diff viewer. See [Feature review](FEATURE-REVIEW.md) for the contract and owner flow.

## 6. Adapters

An adapter is a pure codec plus a small driver, so most behaviour is tested from fixtures with no processes. demid's per-agent task journals the driver's lines before writing them to the harness, and feeds ordered records back to the driver. Handshakes and stats polls are ordinary commands whose replies come back through `decode`.

```rust
enum HarnessId { Pi, Claude, Acp(String) }
enum SessionRef { Pi { session_file }, Claude { session_id, cwd }, Acp { agent, session_id, cwd } }
enum HarnessCommand { Send{text, mode, origin}, Interrupt, Dequeue, Compact{instructions}, SetSessionName{name},
    ExportHtml{output_path}, LastAssistantText, GetModels, GetThinkingLevels, SetModel{provider, model},
    SetThinking(String), Respond{native_id, response}, GetState, GetStats, GetCommands, Hydrate{since} }
trait Harness {   // demi_adapters::driver; Pi: pi::PiHarness
    fn id(&self) -> HarnessId;
    fn new_session(&self, agent) -> SessionRef;          // Pi: pi-sessions/<id>/<id>.jsonl
    fn argv(&self, &Launch{agent, session, model, thinking, tools, exclude_tools, mcp, headless}) -> Result<Vec<String>, String>;
    fn driver(&self, agent, launch: u32, cwd) -> Box<dyn Driver>;
    fn entry_tail(&self, &SessionRef) -> Option<String>; // where hydration resumes
    fn builtin_commands(&self) -> Vec<AgentCommand>;     // listable while parked
    fn validate_prompt / validate_thinking / validate_tools(&self, &str) -> Result<(), String>;  // default: allow
}
trait Driver {    // one launch's codec state; Pi: pi::PiDriver wrapping PiCodec
    fn encode(&mut self, &HarnessCommand) -> Result<EncodedCommand{lines, response_ids}, String>;
    fn decode(&mut self, line, at) -> Vec<Output>;       // Event | Settled | Accepted{id, result} | Probed | TurnEnded
                                                          // | Hydrated(Result<Vec<TranscriptEntry>>) | QueueCleared{owner, others} | Control{request_id, result}
    fn decode_oversized(&mut self, head, bytes, at) -> Vec<Output>;   // an `x` record
    fn decode_input(&mut self, line, at) -> Vec<AgentEvent>;         // logged stdin: answers, cancels, ids
    fn expire(&mut self, now) -> Vec<AgentEvent>;  fn next_deadline(&self) -> Option<Timestamp>;
    fn finish(&mut self) -> Vec<AgentEvent>;        // harness gone: close open tools, expire dialogs
    fn set_rate_limit_patterns(&mut self, &[String]);
    fn is_busy(&self) -> bool;  fn has_open_requests(&self) -> bool;
    fn run_generation(&self) -> u64;                 // outer run identity; not compaction, retry or probes
    fn idle(&self) -> Idle;                          // Confirmed | Unconfirmed (probe with GetState) | AwaitingReceipts
}
```
Send origin is normalized `_meta.demi`, correlated by the adapter from logged input (§7). Demi's identity env stays in the daemon.

**Launch validation.** `validate_thinking`/`validate_tools` are pure (no argv, install, session or process) and run at spawn after field resolution, thinking first, before recording the agent. Pi's thinking values are exactly `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`; `pi::validate_tools` rejects only a mix of plain names and `+name`/`-name` modifiers and never rewrites the value. Config validation uses the same thinking helper. Runtime `agents.configure` isn't gated: Pi's live levels rule there.

**Pi behaviour** (facts: [REFERENCE › Pi RPC](REFERENCE.md#pi-rpc-pi-140)):

| | Pi (`pi --mode rpc`) |
|---|---|
| Launch | `pi --mode rpc --session <D>/<id>.jsonl --session-dir <D> --extension <data>/demi/bridge/<sha256>/index.ts` plus resolved model/thinking/tools/exclusions/MCP (§10), `D = ~/.local/share/demi/pi-sessions/<id>`. No `--append-system-prompt`. `--session-dir` keeps `/new` and `/clone` in D. |
| Send | Always `prompt{message, streamingBehavior}`: `"steer"` for steer/auto, `"followUp"` for follow-up (ignored when idle). Never `steer`/`follow_up` commands on an idle agent: they queue without starting a run. |
| Receipts | Correlated `prompt` dispositions `started`/`queued`/`handled`; `handled` is not idle (extensions can start work). `started` opens the run: Pi sends it after `before_agent_start`, ahead of `agent_start`, and settles the run even if it is aborted first (one session-append failure excepted, §7). `queue_update` carries the whole queue. |
| Interrupt | Cancel every open dialog (`cancelled:true`), then `clear_queue`, then `abort`. Cleared texts return to the interrupting client's draft (`agents.interrupt` `{cleared}`; `demi interrupt` prints them), with labels for texts others queued. Interrupts nobody waits on (park, `attach --force`) drop them. Demi's own pushes return to pending, never to a draft. |
| Dequeue | Owner only: `clear_queue` without cancelling dialogs or aborting. Only the owner's texts return in `{cleared}` (`demi dequeue` prints them); texts from other agents are requeued, and Demi's own pushes return to pending. |
| Stats | `get_session_stats` at each settle, at Pi `turn_end` and at most every 10 s mid-run. |
| Status | A `started` receipt or `agent_start` opens a run (`thinking`); `agent_settled{aborted}` closes it; `get_state.isStreaming` for idle probes. |
| Compact | `compact{customInstructions}`; refused while busy, since Pi aborts the active run. |
| Questions | `extension_ui_request` select/confirm/input/editor; an optional `timeout` auto-resolves silently (`_meta.demi.timeoutMs`). |
| MCP | the owner's `mcp` extension (§10) |
| Attach | `pi --session <file> --session-dir <D>` (§8) |
| Hydrate | `get_entries{since?}` from relaunched headless Pi (below) |
| Session lock | none; the lease enforces it |

**Slash commands and session controls.** `agents.commands` merges Pi's live `get_commands` (names preserved exactly, `name:1` suffixes included) with Demi-run built-ins and attach-only Pi built-ins, each with an action: forward the prompt, compact, configure model/thinking, session name/stats/export/copy, or refuse as attach-only. A slash send is checked against the live catalog (fetched first if missing). Unless Pi has a same-named dynamic command, demid refuses `/compact`, `/model`, `/thinking`, `/name`, `/session`, `/export`, `/copy` as prompts (Pi would pass them to the model). A successful `agents.configure` stores Pi's reported model/thinking as the launch selection (row and spec), so relaunch and attach pass them and later dispatches inherit them.

**Pi codec.** A reducer holding just enough state to reassemble streams. `message_update` deltas → message/thought chunks; tool execution events → tool calls (nested executions shown top-level); a correlated `started` receipt → thinking; `agent_settled` → idle; `compaction_*` → markers; `extension_ui_request` → interaction, notice, widget or status line (`setStatus` with no text clears its key); the `role:"system"` `message_end` is hidden; an assistant error or exhausted retry is held until `agent_settled`: aborted settles are interruptions, errors matching the rate-limit patterns become `RateLimited`, other errors one failure notice. Image blocks become ACP image content (display only). Always close tool items, even on interrupt.

**Pi driver.** LF-only framing, 8 MiB record cap (enforced in demid's framing layer), stderr tail (§4), TERM → KILL on shutdown. `decode_oversized` skips an oversized `agent_end` (its messages were streamed); fails an oversized `get_entries` hydration with one notice ("couldn't load Pi's session after attach"), the lease `failed` and the agent idle; and turns any other into a "dropped an oversized Pi record" warning with its size and first 200 bytes (an oversized `tool_execution_end` leaves the tool to close as failed).

**Tool classification** is data, not code (`demi-adapters/src/tools.rs`); unknown tools get the generic row.

| ToolKind | Pi |
|---|---|
| read | `read`, `ls` |
| search | `grep`, `find` |
| edit | `edit`, `write` |
| execute | `bash` |
| fetch | `web_fetch`, `web_search` |
| delegate | `subagent` (owner ext) |
| todo | `todo` |
| mcp | `mcp` proxy (unwrap `invoke-tool` to the real name) |
| question | `ask_user_question` |

**Hydration.** A session's transcript comes from its per-launch journals. Turns made while attached aren't in them, so after every attach the transcript re-hydrates from Pi, display-only (nothing goes back to Pi). Before the attached TUI starts, `Harness::entry_tail` stores the session file's last entry id in the lease as `since`. After it exits, relaunched RPC Pi answers `get_entries{since}`; the adapter walks the parent chain back from `leafId` to `since` and appends that suffix (compaction entries become markers; shown `custom_message` entries become notices). If the walk misses `since`, the user navigated in Pi, and the new branch is appended after a "branch changed in Pi" notice. With no `since`, the whole branch is read once. Request ids are `d<n>`, and the logged `since` decides suffix or full read, so replay and paging rebuild the same display. Only a `resuming` lease hydrates.

**Testing.** Codec tests snapshot `fixtures/pi/*.jsonl` plus synthetic fixtures in `crates/demi-adapters/tests/fixtures/`. `demi-it` drives writer cleanup, daemon, attach and PTY tests offline under a temporary HOME and `JJ_CONFIG`. Its `scripted-pi` peer matches exact requests and emits only declared Pi wire records; it does not model Pi scheduling or persist sessions. TUI tests use a Rust PTY and `vt100`; workspace tests use disposable jj repos; attach suites use a scripted zmx fixture, and sandboxes point `DEMI_ZMX_COMMAND` at a nonexistent path by default. See [integration harness migration](INTEGRATION-TEST-MIGRATION.md) for fixture boundaries and historical evidence. Scripted Linux tests are not live Pi/zmx or macOS evidence.

## 7. Normalized vocabulary

Every layer above the adapters speaks one ACP-shaped vocabulary. `demi-protocol` uses `agent-client-protocol-schema =1.12.0` (types only) for transcript items, `SessionUpdate`s (message/thought chunks, `ToolCall`/`ToolCallUpdate` with `ToolKind` and `Diff`, `Plan`, `UsageUpdate`, `AvailableCommandsUpdate`, `SessionInfoUpdate`), permission requests and elicitation forms. Demi-only data stays Demi types. Unstable ACP features stay off.

- `AgentEvent` = `Update(SessionUpdate)` | `Status{status, detail?}` | `Usage(UsageSnapshot)` | `Widget{key, lines?, placement}` | `StatusLine{key, text?}` | `Queue([QueuedMessage{text, follow_up, origin?}])` | `InteractionOpen` | `InteractionClose{request_id, outcome: Answered|Cancelled|Expired}` | `Hydrated` (refetch `transcript.get`) | `Raw(json)` (debug).
- `RunStatus` = `Starting|Idle|Thinking|Tool|WaitingInput|Compacting|Retrying|RateLimited|Error`. Mid-turn = Thinking, Tool, WaitingInput, Compacting, Retrying. An interrupted settle is `Idle` with detail `interrupted`. A send to an idle agent reports `Thinking` from Pi's `started` receipt, persisted and published before the send (or result delivery) is answered, so `ls`, the TUI, capacity, auto-park and push never see the pre-send idle row; the settle or the process exit returns it to `Idle`. **Limit:** if Pi fails between its receipt and its run (a session append error, REFERENCE), Pi itself stays streaming and the row stays `thinking` until the agent is stopped.
- `UsageSnapshot{input, output, cache_read, cache_write, cost_usd?, context?: {used?, window, percent?}, model?, at}` (ACP's `UsageUpdate` has no cache counters). The registry keeps the latest snapshot and status; only the live launch's transcript and ring are resident.
- `_meta.demi` (`DemiMeta`): `origin` (Human|Director|Agent|Demi|Harness), `multiline`, `toolKind` (delegate, todo, mcp, question), `toolTitleHasMetadata` (missing = false), `timeoutMs`. Origin comes from the caller identity; `demi resume` prompts are `Demi`; a resume prefix on an external send keeps the sender's origin.
- Pi doesn't propagate `_meta` from `prompt`, so the adapter correlates exact logged prompt text to `UserMessageChunk._meta.demi.origin`, across queue delivery, replay and paging, without assuming receipt order is delivery order. **Limit:** transformed or unlogged input (including hydrated attached turns) and identical outstanding texts from different senders get no origin. This metadata never reaches Pi's session or model.
- Streaming text is chunks keyed by message id (`L<launch>m<k>` for Pi). `TranscriptEntry{at, update}` is one coalesced item from `demi_protocol::transcript::Transcript`.
- An unknown `sessionUpdate` tag fails the event, so client and daemon must share a protocol version.

**Interaction requests** form one inbox. They decode as ACP `RequestPermissionRequest` or `CreateElicitationRequest` (`demi_protocol::interaction`); Pi dialogs are one-property forms whose `answer` is an enum (select), boolean (confirm) or string (input; editor adds `multiline`), with the harness `native_id` and any `timeoutMs`. `ask_user_question` arrives through its RPC fallback as a sequence: a select with options like `"1. red — Choose red."` plus `"Type something."` (leading to an input); multi-select as an input with numbered options and placeholder `"1,3"`.

Open requests persist across restarts, set `WaitingInput` and notify (§12). They never expire on a Demi timer (owner); a harness timeout closes them `Expired` at the deadline. They close `Cancelled` when the harness withdraws them or Demi cancels them on interrupt, park or attach; a later answer is ignored. Routing is §11.

## 8. Attach

Pi can't attach a TUI to a running RPC process and doesn't lock its session, so each agent has one **control lease**: one process drives the session at a time.

```
headless ─attach.begin─▶ releasing ─child exited─▶ attached ─TUI exited─▶ resuming ─▶ headless
```

States `releasing`, `attached`, `resuming`, `completed`, `failed` persist in `attach_leases` before each external step. zmx sessions and receipts are named per lease (`demi-<id>-<lease>`, `attach.<lease>.exit`). Host contract: [`crates/demi-daemon/ATTACH.md`](../crates/demi-daemon/ATTACH.md). The idle gate and hydration belong to the harness (`Driver::idle`, `Harness::entry_tail`); the lease and zmx stay in the daemon.

- **Begin.** `attach.begin(id, force)` returns `{leaseId, argv, cwd, env, unsetEnv, zmxSession}`; the client suspends its UI, runs `argv` in `cwd`, merges `env` and removes `unsetEnv`. Refused for a `failed` agent (naming the reason and the way out) and for a stopped dispatch never launched (`demi resume` first: its workspace must exist). A second begin during release names `demi attach --release <agent>`; during return it says retry; on a live `attached` lease it returns that lease. A dormant agent reserves capacity or is refused with resume advice.
- **Release.** By default wait for idle (dialogs stay answerable; `agents.interrupt` ends the wait); `force` cancels dialogs, drops the queue and aborts. Stdin closes only after every logged prompt's receipt and a later idle `get_state`. While a lease is active, `send`, `stop`, `kill` and `resume` refuse. A daemon restart fails an interrupted release rather than restarting the handoff. **Cancel:** while stdin is open, `attach.release` ends the lease `failed` and the agent keeps running; after that it is too late. The CLI announces the wait and turns Ctrl+C, hangup or SIGTERM into a cancel (too late: Ctrl+C attaches anyway). In the TUI, Ctrl+C interrupts and `q` leaves the wait pending.
- **Attached.** demid creates and watches the zmx session; the client only attaches (`ctrl+\` detaches; return any time). No `DEMI_HEADLESS`. `attach.end(id, leaseId)` only reports fresh status (`resuming` or `completed` once Pi exits); it never ends the lease, and old lease ids are refused. The transcript pauses and catches up on return.
- **Writer exclusivity** (owner): the lease, generation-specific authority, and `shim.lock`. In the zmx session, private `demi attach-exec` takes the lock, checks that its lease generation is still authorized, and durably marks may-start before starting foreground Pi. It records cleanup proof under the lock after reaping. The lock is close-on-exec for Pi, so a dead helper can free it without proving Pi died; missing proof then blocks. Coordination only, not security.
- **Return.** Confirmed session disappearance plus positive same-generation cleanup proof permits return; the authority is revoked under the lock to reject late starts. If Pi ran, `resuming` relaunches idle headless Pi on the same `SessionRef` and hydrates (§6), sending nothing. A live session, held lock, unproved cleanup or zmx probe error prevents automatic return. Manual release refuses a listed session, held lock or unproved cleanup, but can end a stuck lease on positive writer proof even if listing zmx fails. It marks the lease `failed`, parks a worker, and stops a director; it does not launch Pi. A daemon restart during `resuming` fails the handoff; it does not issue hydration or launch again.

**zmx contract** (zmx 0.8.1; facts in [REFERENCE › Terminal tools](REFERENCE.md#terminal-tools)). Every call runs with `ZMX_DIR=<runtime>/zmx` and `ZMX_SESSION` unset.

| Step | Command |
|---|---|
| create (demid) | `zmx attach --labels demi_agent=<id> demi-<id>-<lease> <demi> attach-exec --lock <agentDir>/shim.lock --exit <agentDir>/attach.<lease>.exit --authority <agentDir>/attach.<lease>.authority -- <pi argv…>` with null stdin, no shell, no `--` before the session name; returns at once while Pi runs in a zmx PTY. |
| attach (client) | `zmx attach demi-<id>-<lease>` in the foreground (`space a`, `demi attach`). |
| exit watch (demid) | poll `zmx list` (timeout-bounded, every 250 ms); the session disappears about 1 s after Pi exits. Never `zmx wait` (loses the exit code; hence the receipt) or `zmx run`. |

**Session switches while attached are unsupported** (owner; SCOPE). Demi never changes an agent's `SessionRef`: after `/new`, `/resume`, `/fork` or `/clone` in Pi, that work stays in Pi's files, unshown, and the next headless launch reopens Demi's file. A `/tree` move inside Demi's file is shown (§6 Hydration).

## 9. Workspaces

Demi owns workspace placement. A dispatch can create an **isolated** linked jj workspace (`--isolated` or `--base`), request **shared** placement (`--shared`), or **join** a particular registered workspace (`--join <workspace-id>`). It does not infer a grant from a cwd. Standalone owner/director scouting can use an unmanaged shared checkout; a managed caller's same-repo shared dispatch instead uses its own workspace. A managed caller working across repositories must explicitly isolate. A worker's join is restricted to its project scope. A director may join or use a managed source only within its own tree; the owner remains global. Shared writers must coordinate their file edits and jj operations; shared placement is not read-only enforcement.

**Admission.** Demid resolves the source, workspace placement and exact isolated base before queueing. It persists the decision so admission after capacity is freed or after restart cannot reinterpret the request, use a fallback cwd, or pick a newer base. Only the owning plan creates its workspace. An invalid source/base fails dispatch; a later creation/verification failure fails the agent before launching the harness. Existing workspace users are explicit registry members, including queued joiners. A caller cannot move a worker to another workspace after dispatch.

**jj** (colocated git + jj counts as jj; detected with `jj root`). Naming, creation, stale handling and forget run under a per-repository lock keyed by the canonical owning store (`.jj/repo`).

| Operation | Behaviour |
|---|---|
| Create | `jj --config snapshot.auto-update-stale=false workspace add [--colocate] --name <jj name> -r <base commit> <path>` uses a daemon-allocated name and directory below the managed root. A base must resolve to one non-root commit. The default is `trunk()`, or the parent's snapshotted `@` for a same-repo isolated child. There is no `jj new` in the parent and no fallback workspace. The recorded pin is an exact initial base, not protection from later jj rewrites. `workspace add` itself may snapshot its source workspace, including a dirty external checkout; Demi neither lands changes nor deliberately moves trunk or switches the source to a new change. |
| Verify and observe | Before using a managed workspace, Demi checks its registered root, jj workspace name and owning store. On settle and exit a snapshot and diff against the pin updates the row. `demi diff <agent>` returns the current git-format diff; `demi review` instead shows an immutable round. |
| Land | No land action (owner; SCOPE). Conflicts are jj conflicts; resolving one is a dispatchable task. |
| Forget | Target the workspace's creator, not a joined member. Demi refuses while there are protected writers, active leases or other registered users of a workspace being disposed of. It checks the recorded root, name and store before touching a managed directory; a different workspace or an unproved partial create isn't ownership. Choose `--delete-dir` on the initial forget to delete the verified directory and cache; choosing to keep the directory releases it from Demi management. There is no later directory deletion through Demi. Managed descendant workspaces must be deleted when their creator is reaped rather than left without an addressable agent. Removing a joiner keeps its creator's workspace. |
| Stale | Rewriting an agent's working-copy commit from another workspace with a tree change (squash out, rebase) makes its workspace stale (REFERENCE › jj). Demi flags it in memory (`workspaceStale`; `stale` in `demi ls` and the TUI) when a verified workspace operation fails that way. **Before each new turn** of an agent alone in an active Demi-owned workspace (a send or delivery to a settled agent, or a relaunch), Demi runs `jj util snapshot`; if stale, `workspace update-stale`, then clears the flag and recomputes the diffstat. Never mid-turn, in shared mode or in a joined workspace; failure refuses the turn (or fails the relaunch), without retries. If jj kept unsnapshotted edits in a separate commit, Demi finds it (the visible head carrying the old change id at the stale operation), shows `workspaceNotice` (`unsaved edits kept in commit <id> (<files>): …`) and prepends to the next turn-starting prompt a `[Demi]` note telling the agent to `jj restore --from <id> --into @ <files>` (whole files) and then `jj abandon <id>`. Forgetting a stale workspace runs update-stale instead of snapshotting and reports `keptEdits {commit, files}`. The flag isn't persisted; the pre-turn probe rediscovers it. |
| Concurrency | The op log merges concurrent operations; never point two writers at one change. |

**Registry errors fail closed.** An undecodable workspace row is an error naming it: it fails isolated creation (the name check reads every workspace) and any lookup reaching it. `attach.begin` reports registry errors rather than treating them as no launch. Removal and forget refuse when they can't establish users or ownership.

**Build caches.** Don't share one Cargo `target` across jj workspaces of a repo: Cargo reused another workspace's compiled crate (REFERENCE › Crates and libraries). Use `[launch.env]` over `DEMI_CACHE_DIR` (§4, §10).

## 10. Capabilities

Demi doesn't implement capabilities; it chooses a loadout (model, thinking, tools, MCP servers) and passes it at launch.

**Pi agent directory.** Resolved once at daemon start as Pi 1.4's `getAgentDir()`: unset or empty `PI_CODING_AGENT_DIR` means `~/.pi/agent`; `~` or a leading `~/` expands against `HOME` (`~user` doesn't); a local `file://` URL becomes its path; any other relative value is anchored to the daemon's cwd. The absolute result feeds the MCP catalog and is passed to every Pi launch.

**Launch fields.** `demi dispatch --model/--thinking/--tools/--mcp/--isolated/--base/--shared/--join` or the bridge `dispatch` fields. An unset field resolves dispatch → the caller's persisted selection (including a successful `/model` or `/thinking`) → `[defaults]` → default (`inherit` for MCP; harness default otherwise) (owner). Exceptions (owner): workspace follows §9 (the director's shared placement isn't inherited); tools are never inherited from the director, so its agents take the dispatch or `[defaults]`. Only Pi launches; other harness ids parse but are refused at spawn. `--model`, `--thinking` and `--tools` are passed on every launch, relaunch and attach.

**Snapshot boundary.** The resolved options (model, thinking, tools, MCP selection, workspace, provider environment) are fixed in the spec at dispatch; only a successful `agents.configure` rewrites model/thinking later. **Limit:** a model or thinking change made inside attached Pi isn't read back, so the next headless launch reverts it; change it from Demi.

**Launch environment.** `[launch.env]` and `[repos."<absolute path>".env]` are `NAME = "template"` tables applied to every launch. Templates expand `{cache}` (`DEMI_CACHE_DIR`), `{workspace}` (the Demi workspace dir) and `{repo}` (the workspace's `repo_root`, else the cwd's nearest `.jj` ancestor); `{{`/`}}` are literal braces; any other placeholder refuses startup. A variable whose place the launch lacks is omitted and removed from the inherited environment (a dispatch-time value still applies). A repo table applies when its path and `{repo}` canonicalize equal and wins by name over the global table; both win over the dispatch-time environment. `DEMI_*`, `PI_CODING_AGENT_DIR` and `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT` can't be configured. Applies on daemon restart.
```toml
[launch.env]
CARGO_TARGET_DIR = "{cache}/target"
```

**System prompt.** Demi passes no `--append-system-prompt`, so Pi's own `APPEND_SYSTEM.md` discovery applies. The bridge adds a role-gated structured section in `before_agent_start`:
- the director's (§11);
- `demi_worker` for every other agent (owner): its name and id and its parent's (looked up with `agents.get`, at most 2 s, falling back to ids and retrying next turn; then fixed until relaunch so prompt caching holds); do the task itself; use Pi's `subagent` for short bounded help and Demi agents only for long-running or parallel work; message the parent only for blockers or questions; the final answer is the delivered result; keep build outputs under `$DEMI_CACHE_DIR`. Guidance, not enforcement.

Files earlier builds wrote under `$XDG_DATA_HOME/demi/pi-system-prompts/` are unused and not pruned.

**Pi tool allowlists.** `SpawnSpec.tools` is persisted and passed on every launch. A plain-name allowlist gets Demi's bridge tools appended (`dispatch`, `send`, `agents`, `stop`, `remove`, `wait`, `result`, `inbox`, `answer`, `board_read`, `board_post`, `publish_feature_handoff`, deduplicated); modifier-only lists pass unchanged; mixed lists are refused before recording the agent. A `-name` modifier removes only Pi's built-in tools, not extension tools (REFERENCE).

**Director tool exclusions.** `[director] exclude_tools` (owner uses `["subagent"]`) passes `--exclude-tools` on every director launch, so it delegates only through `dispatch` (owner). Read at each launch (after a daemon restart), never stored on the spec, so its agents keep the tools. Entries are names or Pi `*` patterns; startup refuses an entry matching a bridge tool (`dispatch`, `*`, `d*`), empty names, and names with commas or whitespace.

**MCP scoping.** `mcp.catalog(cwd)` reads `$PI_CODING_AGENT_DIR/mcp.json` plus `<cwd>/.mcp.json` (project wins by name), never connecting; entries without a usable `command` or `url` are `invalid`; malformed files are path-bearing errors. A selection is names, `inherit` or `none` (dispatch → caller's selection → `[defaults]` → `inherit`).
- **Names/none** pass the owner's `mcp` extension flag `--mcp <name,…>`, which enables exactly those (empty = none), ignoring saved state.
- **Inherit** passes no flag. At dispatch the bridge reads the generic provider registry `Symbol.for("pi-extensions.subagent.environment-providers.v1")` and sends the returned environment with the spawn; demid persists it. The MCP extension's `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT` (names plus config hashes, no credentials) restores matching servers. With no snapshot the extension behaves as for any session; Demi never invents parent state.
- Headless, relaunched and attached Pi get the same selection. The extension reapplies explicit flags on each `session_start` and `/tree` restores branch state, so this initializes rather than denies. Mocked tests only; live behaviour unverified.

**Skills and commands.** Harnesses discover skills themselves (SCOPE); Demi offers them as `/` completions. TUI-only Pi built-ins need an attach.

**Permissions.** No sandbox; Pi has no gate beyond its extensions.

**Extensions in headless workers.** Left alone; no self-disable code (owner; SCOPE). With the owner's defaults, headless Pi showed only empty `setStatus` calls and one stderr warning (S3). `--no-extensions` plus an explicit list is optional memory tuning.

## 11. Dispatch

Ports `/vibe` semantics out of the Pi process into the daemon.

| Role | Description |
|---|---|
| Director | Parentless depth-zero root with its own Pi session, child tree, and director prompt section. The TUI ensures and selects the primary by default. The primary's data cwd is `director/`; each named peer has its own ID-derived cwd under `directors/`. These aren't working repos: dispatch uses an explicit absolute `cwd`. Launch a peer from the TUI or `demi director create <name> [--task <text>]`; a director's bridge can use `director_create` only as a one-shot launch control, not as dispatch. `demi director new` replaces only the primary when idle and unattached; the old row and session remain, and its children, result destinations and pending request routes move atomically (delivered routes of still-open questions are re-pended). The primary is protected from removal; a stopped peer can be removed after its descendants, under the ordinary removal checks. Directors do not park or auto-park; use Kill and explicit Resume. The owner's Resume All still covers interrupted and rate-limited agents across the forest. |
| Worker | Any agent started by the director, another agent or the owner. Every agent has the dispatch tools; no default depth limit. Results and requests go to its parent; children join its workspace by default (§9). |
| Owner | Everything a director can do, from the TUI or CLI. |

In-harness subagents (Pi's `subagent`) are not Demi agents: they show as `delegate` tool items.

**Tools** (`demi-bridge`, native Pi tools; names and ids resolve through `agents.resolve`):

| Tool | Args | Returns |
|---|---|---|
| `dispatch` | `task, name?, cwd?, workspace? (shared/isolated/join:<ws>), base? (implies isolated), model?, thinking?, tools?, mcp?, no_queue?` | the new agent's compact row; role fixed to worker; provider environment collected (§10) |
| `director_create` | `name, task?` (director bridge only) | independent director id/name; no follow-up privileges |
| `send` | `agent_id, message, mode? (auto/steer/follow_up)` | disposition; arrives wrapped (§5 Agent reach) |
| `wait` | `agent_ids?, timeout_ms? (≤120 s)` | settled results, nothing, or an early return for the owner's message |
| `agents` | `filter?` (substring of name or state) | compact rows in this caller's tree, with explicit parent ids |
| `result` | `agent_id, full?` | last settled text (capped unless `full`), status, usage |
| `stop` | `agent_id, mode? (park default/kill)` | lifecycle; descendants only, never itself or its parent |
| `remove` | `agent_id, forget_workspace?` | workspace kept/forgotten and kept edits; `agents.remove` rules (§5) |
| `publish_feature_handoff` | `title?` for first round, `feature_id?, expected_round?` for later rounds, `base, tip, summary` | original lead's pinned managed review round; no owner approval or landing action |
| `inbox` | `agent_ids?` | open requests in the caller's subtree |
| `answer` | `request_id, answer? \| content? \| option_id?, action? (accept/decline/cancel), response?` | answered, or "already answered or no longer open" |

**Attribution and depth.** Parentless workers have depth 1. demid derives `parent_id` and `depth` from the caller's `hello.agentId`, ignoring any payload `parentId`. When `[limits] max_depth` is set, a deeper child is refused (`maximum dispatch depth … exceeded`). `_meta.demi.origin`: human clients `human`, the director `director`, workers `agent`, `demi resume` prompts `demi`; caller-supplied attribution is ignored.

**Interaction routing.** The director is the owner's envoy. Each open request stays in the owner's inbox and gets one persisted route to its direct agent parent (none for a human-parented agent), pushed with the parent's pending results (§5 Push) as `<agent-request id=… agent="w3">` with the request JSON and an `answer with: …` line. Headless parents are marked delivered on the correlated Pi receipt (a raced follow-up: when consumed); an attached parent's bridge gets `bridge.claim` of kind `requests` and acks on the matching custom `message_end`, pending across disconnect and restart. At-least-once, like results (§5). `inbox` lists the caller's descendants (owner: all, or by agent/subtree); `agents.get` scopes `requests` the same way. `answer`/`requests.respond` accept only the owner or an ancestor of the asker. `answer` wraps simple forms (`answer`, with yes/no words as booleans for a confirm; `content`; `option_id` or option name for a permission; `action` accept/decline/cancel); a full `InteractionResponse` in `response` passes through, and `requests.respond` stays strict. An atomic `open → answering` claim makes the first accepted answer win (`already answered` afterwards); a refused harness write restores `open`. A parent that can't answer escalates with a normal send (prompt guidance, no gate).

**Results** are pushed to the parent or claimed by `wait` (§5 Result delivery). The owner is notified when no parent listens (§12).

**Rate limits.** A rate-limited Pi agent is `Stopped{RateLimited}` (reset time unknown), its process parked; it resumes like an interrupted agent and never queues or switches harness (owner; SCOPE). The adapter matches `[rate_limit] patterns` against an exhausted retry's `auto_retry_end{success:false}.finalError` and the settled `errorMessage`, after abort classification (an aborted run, including `Retry cancelled`, is never a rate limit). Not a complete classifier (REFERENCE › Pi RPC, Retry). Never provoke a rate limit to record one.

**Limits.** `max_running` and `writers_per_repo` (50 each, owner). A worker holds a slot while starting, attached (or handing its lease back), or mid-turn (status other than `idle`, `error`, `rate_limited`), but not while blocked in a native `wait`, so a parent waiting on children never starves them. Capacity is checked only at admission (dispatch, resume, send-to-relaunch, dormant attach); a live idle worker resumes a turn without admission, so busy workers can briefly exceed the cap. Idle, `wait` start (seen by the 2 s re-check), exit, park, kill, cancellation and launch failure drain the queue in strict FIFO; a repo-blocked head holds up later entries. Registered workspace members are writers, grouped by canonical owning jj root; users of unmanaged shared checkouts are assumed read-only (not enforced). The primary director never counts. Peer directors share the worker admission FIFO and running-slot rules on create, dormant attach and relaunch. This is not a limit on the total number of idle sessions. Over a cap, worker dispatch queues unless `noQueue` (`--no-queue`, bridge `no_queue`). A send to a queued agent returns `queued` and is stored (wrapped, with mode and origin) for delivery after the launch prompt. Stopping a queued agent keeps those messages in `held_prompts`; the next resume delivers them after its own prompt, the next send before its text (a never-launched agent's task first), and a relaunching delivery delivers them too; attach never does. The row's `held` count shows in `demi ls` and the TUI (`Held: N until the next send or resume`). Startup never queues interrupted agents. **Limit:** an attached agent keeps its slot while waiting on children.

**Director names.** `[director] name` (owner: `"Demi"`; default `director`) applies only to the primary. Peer names are explicit at creation. Names are case-sensitive, globally unique, nonempty, and may not contain surrounding whitespace or control characters. At daemon startup an explicit name renames only the primary's row and spec; unsetting keeps the persisted name. A name held by any other row refuses the rename; `director new` refuses a collision before stopping the old director. Pi's `/name` label is separate. The bridge re-reads the director's row in `before_agent_start` each turn (≤ 2 s; last good section kept), so a rename reaches the running session; a harness on an older bridge needs a relaunch.

**Project workflow.** The director dispatches one isolated lead per feature and retains that lead for review. Leads choose shared vs isolated placement for each child, post ownership and interfaces on their parent-scoped board, and have siblings pull it at coordination checkpoints. Leads fold subordinate work and reap descendants deepest first after accounting for their changes. The lead's handoff is one pinned review round; only the owner lands. Prompts instruct workers not to provision their own fallback, but arbitrary filesystem and shell commands still run with the owner's OS authority. Results retain agent attribution, owner-prompted markers and at-least-once delivery semantics (§5).

## 12. TUI

**Scope (owner):** the TUI watches and lightly steers: transcripts with tool rendering, the inbox and stats. Most steering goes through a director; full interaction means attach. ratatui + crossterm with the kitty keyboard protocol; keys are built in. The owner sees the whole forest. Create a named peer with `space n` and switch by selecting its tree or pressing `g`. Switching never changes any agent's lifecycle; remembered row selections, drafts and transcript reading positions are local to this TUI, not a new persisted conversation manager.

**Layout**
- **Wide** (≥ 92 columns): tree on the left (`(width / 3).clamp(25, 56)` columns; dragging its right border sets a width from 25 up to leaving the right pane 40 columns, kept for the TUI session only); the right pane shows the focused transcript, or the inbox (list and detail side by side) when focused; the bordered input at the bottom.
- **Director rail (wide chat only):** double-click anywhere inside the sidebar, including its title, empty space, or a row, to toggle between the tree and a nine-column rail. Two completed left clicks on the same row and within one column, with the second press at most 400 ms after the first release, toggle without running either single-click action. Single sidebar clicks wait briefly for that second press (or run before a different click or keyboard action); this prevents selecting another thread when double-clicking its row to expand. Single expanded-tree row clicks still select and focus the tree. The rail shows the first three display graphemes of each top-level director's name, centered and clipped to fit. Prefixes can coincide; the rows remain distinct click targets in natural name order. The director owning the selected conversation is highlighted, including for descendants; a conversation outside any director's tree has no highlight. Click a different rail row to switch threads through the same selector as `g`, restoring that thread's previous agent and draft, or its director if it has no remembered agent. Click the highlighted row to keep the current selection. Wheel-scroll if not all director rows fit.
  - Dragging the expanded divider previews normal resizing. Release at a proposed width of 20 columns or less (five columns past the ordinary minimum) to snap to rail; motion alone does not toggle or overwrite the last committed expanded width. Double-click to restore; the collapsed rail has no pull-out drag. The collapsed preference and dragged width are session-local. Narrow stacking, the inbox and the board use their normal layouts, and returning to wide chat reapplies the rail. Resize cancels a partial gesture. Restoring uses the saved drag width clamped to the current terminal, or the current default if the divider was never dragged.
- **Narrow** (< 92, e.g. a phone over SSH; owner): the input at the bottom and one pane above it following focus: the tree, the inbox, or header plus transcript; no tab or app-name row. `enter` or a tap on a tree row opens a transcript; `esc` returns. The inbox is a list; Enter opens a full-pane detail view (numbered choices); Esc goes back to the list, then the prior pane.
- **Tree:** collapsible nesting; indentation follows drawn nesting (an owner-dispatched worker is top-level), two cells a level, capped at a fifth of the pane (at most 12); deeper rows share the cap. Rows read `name… glyph activity… 34% $1.23 ?N`: live status or the running tool (non-live rows: their lifecycle, `failed: <first reason line>`), context %, cost and open questions, in columns sized over all visible rows so they line up, flush right. The glyph and `?N` always show; the name keeps 10 cells at the median indent, then a 6-cell activity word, cost, context, the rest of the name and the rest of the activity get space in that order; a column shows whole or not at all. Failed and interrupted rows take the `!` glyph (rate-limited stops `⏸`), since turn status resets to idle. The selected row's running tool fills the activity slot but doesn't size it, so selection never moves columns. Names and activity truncate with `…` (grapheme widths). A truncated selected name shows on the tree's bottom border (itself clipped to the pane); clicks on the borders select nothing. Natural name sort. The wheel scrolls without moving the selection. Dim text uses the dimmed foreground, never ANSI dark gray.
- **Header** (two rows, clipped): name tab (bold, reversed cyan) · harness · `provider/id:thinking` (`default model` if none) · workspace · cwd; then status · context % · cost · tokens · diffstat · stale warning · workspace notice. The director's omits workspace, cwd and diffstat. No cache stats. Model and thinking are what Pi last reported via `get_state` (memory only, never inherited); until then, the launch selection.
- **Footer:** spinner, count-free mail glyph, status and hints (`⠋ ✉ <status> · <hints>`; owner). The glyph is muted when empty and pulses (650 ms) for fresh requests, alternating attention-yellow text with a black-on-cyan flash on the glyph only. It does not pulse while the snapshot is stale, disconnected or in flight. The spinner runs while a TUI request is pending or the focused agent or any director is starting, thinking, running a tool, compacting or retrying; it redraws every 100 ms only while active. Successful sends and inbox responses clear only their pending notice, without adding a success acknowledgment; errors and unrelated statuses remain visible.
- **Transcript:** frameless, one column of inset. **Help:** two columns when they fit, else one column scrolled by `j`/`k`.

**Input** (private `demi-tui::editor`). **Helix is the spec** (owner); differences: [DIVERGENCES.md](../crates/demi-tui/src/editor/DIVERGENCES.md). Starts in Insert; Esc enters Normal. ↑/↓ and `k`/`j` move by soft-wrapped visual rows keeping the goal column. Enter submits; mode shows in the indicator and border colour. `handle_key(KeyEvent)` returns an `Outcome`: `Ignored` (falls through to the host route), `Submit(Default|FollowUp)`, `Escape`, `ExternalEditor`, `Yank(s)`. The inbox's text answers use the same editor, but retain their distinct host routing. BackTab normalizes to Tab in the editor; unadmitted key codes return `Ignored` before changing the vertical goal or a pending prefix. Press and Repeat events route; Release is ignored, and exact Ctrl+H becomes Backspace at the terminal input boundary. The editor's drawing helper shares the renderer's theme roles, uses the caller's border and returns the primary terminal cursor; the same layout width drives sizing, wrapping and navigation.
- **`/` popup** (Insert only, never over the header): the focused agent's matching commands with descriptions, exact name first. ↑/↓ or click choose; Enter runs the exact name, the only match or the chosen row, else asks (a bare `/` never runs); Tab completes or extends to the shared prefix. Submitted before the catalog loads, the command waits (draft kept) and runs if the draft is unchanged. When a command is queued to run, its input clears and the popup closes immediately (owner). The reply can report failure but never restores the submitted text or changes newer drafts. A space after `/model` or `/thinking` opens the picker; Esc closes it and keeps the draft.
- **`@` popup:** at a token start, paths under the focused agent's cwd: a bare query fuzzy-matches (nucleo-matcher) a background walk (`ignore` crate: ignore files honoured, `.git`/`.jj` skipped, directory links not followed, at most 50 000 entries); a directory prefix (`~/`, `../`, `./`, `/`, or an existing subdirectory) narrows to it. Tab/Enter insert `@<path> ` (`@<dir>/` keeps the popup open; whitespace quoted `@"…"`). For the director (whose cwd is empty), it searches the TUI's start directory and inserts `~/…` or absolute paths (owner). Typed paths are inserted as typed. The text reaches Pi unchanged. **Limits:** Enter before the listing arrives sends as typed; each `@` token walks again; ranking runs on the UI thread; the 50 000 cap silently truncates.
- **Jump labels:** `gw` in Normal/Select paints two-letter labels in Helix order; typing both selects the word (Select extends). A prefix with no candidate cancels at once.
- **Input boundary:** Press and Repeat events route; Release is ignored. Exact Ctrl+H becomes Backspace (legacy BS `0x08` decodes as Ctrl+H).
- Shift+Tab cycles the thinking level through Pi's levels via `agents.configure`. Busy `/compact` is refused; Pi-screen-only commands say to attach; rejected actions that were not queued and failed ordinary sends keep the draft. Help and the picker are modal: clicks, scrolling and paste never reach panes behind them.

**Keys (outside the input)**

| Key | Action |
|---|---|
| `j`/`k`, `pgup`/`pgdn` | next/previous agent (10 with pg keys) or scroll the transcript; `J`/`K` next/previous agent needing input |
| `enter` / `h` `l` (`←` `→`) | tree: fold/unfold subagents (narrow: `enter` opens the transcript) |
| `tab` | cycle tree → transcript → inbox → input (skips an empty inbox); click focuses a pane |
| `shift+tab` | cycle thinking level |
| `alt+↑` | take the owner's queued messages back into the draft; others' stay queued; the turn continues |
| `↑` / `↓` in an empty input | recall this session's messages to that agent |
| `,` / `.` | previous/next tool, thinking or mail row; `enter` or click expands |
| `i` | focus the input in Insert; `enter` sends (`auto`), `alt+enter` follow-up |
| `r` | focus the inbox |
| `g` | jump to the director (one root); cycle named director threads (several roots) |
| `space` | leader popup: `a` attach, `n` new director thread, `r` inbox, `s` park, `x` kill (`y` confirms; parked → stopped), `d` remove (below), `b` Agent board, `B` repository boards, `v` feature review, `R` resume, `ctrl+r` Resume all, `?` help; expires after 15 s; any key closes it; Esc cancels and still reaches the pane |
| `ctrl+c` | interrupt the selected agent |
| `ctrl+g` | edit the input in `$EDITOR` |
| `?` / `q` | help / quit from the agents pane (agents keep running) |

One private `LEADER` table drives leader dispatch and the popup; leader actions aren't in help (owner). A test keeps help's page step equal to `PAGE_ROWS`.

**Removal** (`space d`, plain keys only, so it works over SSH clients that drop modified keys). The TUI form of `demi remove` (§5 Removal, §9 Forget). The primary director, a queued, starting, running or attached agent, and one with children are refused at once with demid's wording; anything else opens a modal naming the agent and its state, and demid still checks everything. The workspace outcome is always chosen, and each choice is one `agents.remove` call, so a refusal changes nothing: `k`/Enter keeps the workspace (`keep`); `f` forgets it and keeps the directory and cache (`forget_keep_dir`: the `forget` checks, including dormant users); `D` (capital, so `space d d` can't delete) also deletes the Demi-owned directory and cache (`forget`, i.e. `--forget-workspace`). Unavailable choices stay listed with the reason: shared mode (no workspace); a workspace another row names (join, any lifecycle); a workspace already forgotten or never created (`f`; `D` can complete residual cache cleanup but refuses to delete a previously retained directory). Other refusals (unresolved session writer, a user found by cwd or a queued join, a directory not Demi-owned or outside the workspaces root) show demid's message in the result. The result modal (`j`/`k` scroll, any other key or a click closes) says what became of the workspace: kept at its path with the `jj workspace forget` hint, forgotten, or deleted, plus kept stale edits (commit and files) or the refusal; Esc/`n` cancels the confirmation. When the selected row is removed, selection moves to the next row (else the previous one).

**Attach gesture.** `space a` suspends the TUI (alt screen, raw mode, keyboard flags), runs the attach in the foreground, then restores and redraws.

**Inbox.** One list across agents, oldest first; Pi kinds (select, confirm, input, editor) as forms. A peer pane: Tab reaches it (skipped while empty), `r` focuses it, Esc returns to the pane it came from, as does answering the last request. A row under the prompt says how to answer (`enter submit` or `j/k choose · enter answer`; `ctrl+x cancel`). Answering calls `requests.respond`.

**Transcript copy (owner).** Left-drag over visible transcript text highlights it; release copies and shows a green **Copied!** toast for 2 s. Selection snaps to whole graphemes, works in either direction and stays within the viewport. Rows carry logical text with cell-to-byte provenance from the pinned renderer's unmodified output, so soft wraps add no newlines or indentation, real breaks and tabs survive, Markdown copies rendered text, and table cells copy their logical text (tabs between columns, newlines between rows; borders and padding excluded). Chrome, gutters and images aren't copied. Scrolling, keys, agent changes, resize or changed content cancel a drag; a tool click toggles on release. Drag copies, yanks and `/copy` go both to OSC 52 (works over SSH and zmx) and to arboard (created lazily, kept for the TUI's life); either succeeding counts. **Limits:** a terminal ignoring OSC 52 drops it silently; copies over 1 MiB of base64 skip OSC 52; the arboard copy can be lost when the TUI exits on Linux without a clipboard manager.

**Notifications.** Desktop alerts fire when a request opens, when a worker settles with no listening parent (no stop intent and a live headless launch, an eligible parked parent, or an attached lease with a live bridge), and on an error or rate-limit stop (classified by status, never notice text). They are debounced per agent (2 s) and suppressed while a connected TUI shows that agent focused (`tui.presence`; attach and `$EDITOR` mark it hidden). demid runs `notify-rust` in a short-lived helper (`demi __notify`) with the first TUI's desktop environment; without one, or on failure, it logs once and skips. The bell rings for new requests except the focused agent's; requests open at startup don't ring. The kitty title is `demi (N)` open requests. `[notify] desktop`/`bell` toggle them. The owner has tested notifications.

**Phone push (owner, opt-in).** `[notify.ntfy]` needs `server_url` (absolute HTTP(S), host, optional path prefix; no credentials, query or fragment) and `topic` (1–64 ASCII alphanumerics, `_`, `-`, appended as a path segment); invalid refuses startup; changes need a restart. ntfy.sh topics are public: use HTTPS and an unguessable topic. Self-hosted iOS delivery needs server-side `upstream-base-url` (REFERENCE › ntfy).
- **What alerts:** each top-level director independently (same opt-in destination, named bodies): an open request; an error/rate-limit stop or failed/interrupted lifecycle; and a successful settlement **only when its current subtree is quiet**. All descendants count; unrelated human-parented work does not. Queued, starting and attached rows block; running rows must be idle with no queued prompt, stop intent or outstanding actor work/receipt. Open requests and pending results/routes in the tree also block. Director and descendant row changes trigger a fresh idle check, with a 2 s fallback. An empty new director, abort or stop is not completion.
- **Dedupe:** questions by request id; errors once per `(director, launch, run, settled turn)`, where the run is the driver's `run_generation` (Pi advances it at the first `started` receipt or `agent_start` after `agent_settled`; compaction, retries and probes don't), so a live error and its settled failure alert once; rate-limited beats error. Idle must hold 2 s and re-arms only after meaningful live work in the director's subtree, never on passive stats or `queued`/`handled` receipts. On restart each director's historical state is silently baselined after replay, independently of other trees. A failed send consumes its identity; state is memory-only, with no retries.
- **Transport:** `curl` run directly (no shell; `.curlrc`, globbing, retries and redirects off); only HTTP 2xx counts. Explicit `--url`; static ASCII `Title`, emoji `Tags` and `Priority: 3`; a generic plain-text body on stdin. Only a control-stripped director name (≤ 120 chars) is dynamic; no question or error text, paths or transcripts (owner). Deadlines and an outer kill timeout bound curl; `daemon.shutdown` reaps in-flight curls. No push for attached-director questions or errors (no live stream), and an attach blocks aggregate idle.

**Rendering.**
- `demi-render` takes normalized items only (no wire types, I/O or terminal backend); `TranscriptView::sync` re-renders changed entries. One row map serves layout and clicks; lines come pre-wrapped, one per screen row; items cache by `(id, revision, width, view, theme)`. A changed message re-renders whole.
- **Density first (owner):** most tool calls are one row, `name <state> <params…>  <summary>`, indented two columns with thinking rows; click or `enter` expands (edits as highlighted diffs, execute rows as wrapped output). One blank row separates prose from each run of tool/thinking/mail rows and surrounds each owner message; no other separators. Owner messages are flush left in bold cyan, unmarked. Tool names bold magenta; parameters, summaries and expanded Markdown dimmed; failures red. Thinking is one expandable row in dim italic `Indexed(248)` gray, never ANSI `Gray` (purple in the owner's palette: REFERENCE › Thinking color).
- Dispatch titles carry agent name, model and thinking; with `toolTitleHasMetadata` the generic success summary is dropped. Rendering never inspects Pi result details.
- Thinking and prose tool results (`Delegate`: harness subagents and Demi's `wait`/`result`; `Fetch`) render as Markdown; read, search, terminal, diff, `dispatch` and unknown output stay literal.
- **Envelopes:** text made only of `<agent-result>`, `<agent-message>` and `<agent-request>` envelopes renders one heading per envelope (`name · status · turn N`, `from · message`, `agent · question`) over its Markdown body (a request's JSON as a code block; a non-`done` status red). A user row that is wholly envelopes is **mail**: one collapsed row stepped to by `,`/`.`, showing the first heading, a gist and `(+N more)`. Anything else renders as Markdown with literal tags.
- Other raw HTML shows as inert text (a tag never crosses a blank line; code and autolinks untouched; at most 16 reparses, then the renderer's literal fallback).
- Code uses two-face's `ansi` theme; diffs red/green gutters; transcript body rows set no background or RGB colour. Mermaid via `merman`: an image when graphics are on, else ASCII (`OverflowPolicy::Error`), else a notice plus source.

**Images and diagrams** (display only).
- **Detection:** only when `TERM`/`TERM_PROGRAM` name kitty or Ghostty or `KITTY_WINDOW_ID` is set, on a terminal, the TUI sends kitty's graphics query (`a=q`, id 31) then DA1 before crossterm starts, waiting up to 1 s (keys typed meanwhile are dropped). Graphics are on only if `OK` arrives before DA1. A filter then swallows a late APC reply (≤ 5 s) or DA1 prefix (≤ 1 s), replaying non-matching keys within 100 ms. **Limit:** not lossless: real keys completing a consumed prefix look like a reply, and a late tail can reach the editor. A terminal that never answers DA1 delays startup 1 s.
- **Drawing:** kitty Unicode placeholders, so image rows are ordinary text and scrolling, clipping and hit-testing need nothing special. Each draw transmits not-yet-held visible images (`a=T,U=1,f=100`, base64 PNG, 4096-byte chunks, `q=2`) and deletes unused ones (`a=d,d=I`); visible images are re-sent after attach, `$EDITOR` or resize. Natural size, shrunk to the pane width and ≤ 30 rows; the same image at the same size keeps its id. Cell size from the terminal's pixel size (8×16 default).
- **Sources:** Pi image blocks (`read` of an image, user messages); payloads over 6 MiB of base64 are dropped. A tool's image shows when expanded (collapsed: `image/png 800×600`); without graphics, `[image: image/png 800×600]`. A complete Mermaid block renders as a PNG (resvg, system fonts, scale 2, white background), cached by source; streaming, failure or no graphics fall back to ASCII. Thinking keeps ASCII. Mermaid PNG is always built in (owner).
- **Memory:** payloads stay base64; decoding is transient (capped at 128 MiB); prepared PNGs share a 64 MiB cache. Animation shows the first frame.

**Performance.** Only the focused transcript renders. Input polls every 35 ms; redraws happen only on change; pushed events coalesce into one sync per loop turn (≤ 4096). M1 budgets (release, fake Pi, quiet 4-core Linux; not guarantees): first paint ≤ 150 ms up to 1000 entries (measured 125–140 ms); streaming p95 ≤ 150 ms with no stall over 500 ms at ~160 deltas/s (measured 125–133 ms). Method: [PUSH-EVIDENCE](../crates/demi-tui/PUSH-EVIDENCE.md).
