# Demi design

The single implementation design. Verified external facts and evidence: [REFERENCE.md](REFERENCE.md). Owner decisions still pending: [OPEN-QUESTIONS.md](OPEN-QUESTIONS.md), cited here by topic. Progress: [STATUS.md](../STATUS.md).

1 Decision · 2 Product · 3 Architecture · 4 Process model · 5 Daemon API · 6 Adapters · 7 Normalized vocabulary · 8 Attach · 9 Workspaces · 10 Profiles and capabilities · 11 Dispatch · 12 TUI · 13 Roadmap and risks · 14 Gaps and required research

## 1. Decision (ADR-0006)

**Status:** Rust/dispatcher direction confirmed by the owner 2026-10-23; detailed design remains a proposal except for explicit chat decisions recorded in [OPEN-QUESTIONS.md](OPEN-QUESTIONS.md). Proposed 2026-10-22. It supersedes ADR-0001 to ADR-0005, which have been removed from the tree. The last revision that contains them is jj change `wzoqpvnp` (commit `9131f834`).

**Context.** The previous Demi reached about 85k lines of Rust in 11 days. It built its own agent loop and provider layer (Rig), effect ledger, context store, Wasm extension host, tools and TUI. None of that is the product, and it still had no prompt-cache accounting. The product the owner wants:
- dispatch work from a central agent to many agents in any repo, each in its own jj workspace;
- keep those agents running in the background;
- watch, steer and answer them from one terminal;
- jump into any one of them.

Pi RPC and Claude Code headless stream-json already expose the structured control this needs, and both resume their sessions in their own TUIs. The owner's `/vibe` mode already proves the director/worker model on Pi RPC. No existing orchestrator combines structured control, jj workspaces and a terminal-only UX.

**Decision.**
1. Demi never runs an agent loop, calls a model provider, implements tools, or manages context or compaction. The harnesses do that: Pi first, Claude Code second, ACP agents later.
2. Demi consists of:
   - a per-user daemon `demid`, which supervises harness children through per-agent shims so agents survive daemon and UI restarts;
   - a registry;
   - adapters that normalize each harness into one ACP-shaped vocabulary;
   - jj-first workspaces, with a git fallback;
   - dispatch tools for director agents: the Pi extension `demi-bridge` and the MCP server `demi mcp`;
   - a TUI.
3. Attach is a single-writer lease handoff to the harness's own TUI under zmx. There is no live co-attach.
4. Durability belongs to the harnesses: their session files are the source of truth. Demi never replays work. An interrupted turn resumes only when someone sends a message.
5. **Stack: Rust core plus a thin TypeScript Pi package.**
   - The Rust core is one multicall binary: `demi` (TUI and CLI), `demi daemon`, `demi shim` and `demi mcp`, built on tokio, ratatui, rusqlite and nix.
   - `demi-bridge` is TypeScript because Pi extensions must be. Its types are generated from the Rust protocol's JSON Schema.
   - The renderer draws only Demi's normalized items.
   - **No vendored code** (owner): the S5b prototype uses exact-pinned crates: `ratatui 0.30.2`, `tui-markdown 0.3.12` (default features off), `pulldown-cmark 0.13.5`, `syntect 5.3.0` + `two-face 0.5.2+bat-0.26.1`, `similar 3.2.0`, `merman 0.9.2` (ASCII flowchart/sequence), `unicode-width 0.2.2` and `unicode-segmentation 1.13.3`. `tui-markdown` calls itself an experimental PoC; the crate set is a tested proposal, not blanket approval. Merman reflects the owner's preference. **Highlighting uses pure-Rust `fancy`** (owner, Q32), not Onig. **`tui-markdown` is accepted (Q33)** as the only markdown renderer; a pulldown-cmark renderer would replace it only if it proves inadequate, never run alongside it. See [S5b](../spikes/s5b-render-pinned/RESULT.md) and [survey](../spikes/s5b-render-pinned/SURVEY.md).
   - The input editor is built on `helix-core` (S6 passed).
6. **Linux and macOS, equally first-class** (the owner uses macOS as much as Linux; development happens on Linux). No Windows. **No hand-written OS-specific code paths:** use cross-Unix crates (`nix` for POSIX process/fd/signal work, `notify-rust` for desktop notifications, `arboard` for the clipboard) and one path convention for both OSes. Any place where an OS-specific branch seems unavoidable goes to §14 for the owner to decide, rather than being added silently.
7. No sandbox. Agents run with the owner's OS authority. Workspaces are for merge hygiene, not security.

**Why Rust.**
- One binary, so remote hosts and Claude-only hosts need no Node.
- The native shim takes 1.5 MB RSS and a 577 KB binary, against 51 MB for the Node prototype (S2b).
- Instant start.
- Official ACP (`agent-client-protocol`) and MCP (`rmcp`) crates.
- Helix's real editing engine.
- A compiler-checked, long-lived daemon.

The hand-written Pi and Claude serde types remain ours to maintain. S5b estimates 1.2–1.8k owned non-test renderer lines plus tests; the earlier whole-product Rust/TS LOC comparison predates this change and has not been re-estimated.

**Rejected alternatives**

| Alternative | Why not |
|---|---|
| Keep building the Rust harness | Rebuilds what Pi and Claude Code already do. The complexity sits outside the product. |
| Adopt an orchestrator (Claude Squad, agent-of-empires, Paseo, Conductor, cmux) | tmux- or desktop-centric, scrapes the screen for status, no jj, no MCP scoping, no structured stats. |
| Host real TUIs in tmux/zmx and screen-scrape | Loses structured events, stats, interaction routing and steering. The owner dislikes tmux. |
| ACP as the only adapter | No mid-turn steering, lowest-common-denominator stats and compaction, and a weak Pi adapter. ACP stays the *shape* of the vocabulary and a later third adapter. |
| Grow `/vibe` inside Pi | Workers die with the director process. No cross-project view, no other harnesses, and a UI limited to widgets. Its semantics are ported instead. |
| All-TS on pi-tui with Pi's transcript components | The least code (S1 proved it works), but Pi's message and tool schema would become the rendering schema for every harness, and Demi would inherit Pi's UI churn and a Node process per shim. |
| Rust daemon with a TS TUI | Splits the busiest seam (events → rendering) across two toolchains. |
| Claude Code `--bg` as the backend | Can't be combined with stream-json. Used only to discover sessions. |

**Consequences.**
- Gains: prompt caching, compaction, providers, auth and tools are maintained upstream, and harness skills, extensions and MCP keep working inside agents.
- Losses:
  - Demi is coupled to changing wire protocols. Mitigations: tolerant decoding, recorded fixtures and snapshot tests.
  - No live co-attach.
  - Every running agent is a harness process: idle RSS is about 165 MiB for Pi with the owner's extensions (106 MiB with `--no-extensions`) and about 255 MiB for Claude (S3, S4). Parking idle agents mitigates this.
- **Policy:** running the owner's own `claude` under the owner's own subscription is personal use. Demi must never be distributed as a way to route other people's subscription credentials (owner: personal-only).

## 2. Product

**One terminal to direct many coding agents.** You talk to a director agent. It dispatches workers into any directory, each in its own jj workspace, and they keep running after you close the terminal. Demi:
- shows each agent's live progress, context and cost;
- gathers their questions into one inbox;
- lets you steer any agent without stopping it;
- hands you the real Pi or Claude Code TUI when you want to drive one yourself.

**Workflows**
1. **Direct.** `demi` opens a director (a Pi session with Demi's dispatch tools). It dispatches `w1 scout` (shared, read-only) and then `w2 implement` and `w3 tests` (isolated). Results come back to the director by themselves.
2. **Watch.** The agent tree shows each agent's status (thinking, tool, waiting on you, idle, parked), context %, cache-hit %, cost, running nested subagents and workspace diffstat. Selecting an agent streams its transcript, rendered the same way for every harness.
3. **Answer.** Questions and permission prompts go to the worker's director first (the director is your envoy to all agents) and also appear in your inbox with a notification. The director curates and relays them; you answer in the inbox or tell the director to answer on your behalf. The worker then continues.
4. **Steer.** Type into any agent: a busy agent gets the message at its next step (steer) or after the turn (follow-up). `ctrl+c` interrupts. You can also compact, or change the model or thinking level, without attaching.
5. **Jump in.** `space a` waits for the agent to settle (or interrupts it) and runs `pi --session …` or `claude --resume …` inside zmx. Quit or detach to return. The agent then goes back under headless control.
6. **Review.** Open the workspace diff or dispatch a fix. Merging into trunk is always yours (Q14); directors never land. Then forget the workspace.
7. **Leave.** Agents keep working under the daemon. Idle agents are parked to save memory.

**Feature set**

| Area | MVP (M1) | Next (M2–M4) | Later |
|---|---|---|---|
| Harnesses | Pi RPC | Claude Code stream-json (M4) | ACP (Codex, OpenCode, Cursor, Gemini) |
| Persistence | daemon + shims; survives UI and daemon restarts; park/resume | idle auto-park | adopt external sessions |
| Dispatch | `demi dispatch` CLI, human-driven | directors via `demi-bridge` / `demi mcp`; result push; `wait`; limits and queues | budgets |
| Workspaces | jj create, diff, forget; shared mode | land, git fallback, stale handling (M3) | per-repo build-cache policy |
| Visibility | tree, live transcript, context/cache/cost | subagent counts, widgets, status lines, rate-limit meter | transcript search |
| Interaction | inbox: select/confirm/input/editor | director-first routing and inbox tools (Q10); Claude permissions and questionnaires; notifications | |
| Control | send (steer/follow-up), interrupt, stop | compact, model/thinking, slash commands | — |
| Attach | inline handoff via zmx | kitty tab; terminal/editor in workspace (M3) | — |
| Capabilities | profiles from `~/.pi/agent/agents/*.md` | MCP scoping, headless extension exclusions | skill scoping |
| Editing | helix-mode input | helix navigation in tree/transcript | — |
| Hosts | local | — | remote over SSH (field reserved) |

**Screen sketch**

```
┌ agents ───────────────────────────┐┌ w2 · implement · pi · sonnet · ws demi-w2 (+42 −7) ─┐
│ ▼ D  auth-director   idle   18% $0.41│ ▸ thinking (collapsed)                              │
│   ├ w1 scout          ✓ done  9%    ││ read src/auth/session.ts ✓ → 212 lines              │
│   ├ w2 implement      ● edit 38% ⑂2 ││ edit src/auth/session.ts ✓ (+12 −3)                 │
│   └ w3 tests          ? needs you   ││ bash: npm test ● running…                           │
│ ▶ D  infra-director  parked         ││ I've split the refresh path; running the tests now.  │
│ inbox (1)  w3: "Which fixture…?"   │├──────────────────────────────────────────────────────┤
└────────────────────────────────────┘│ NORMAL  steer w2 ▸ also cover the expired-token case │
 ⑂2 nested subagents  ? open request  ● busy  ✓ settled └──────────────────────────────────┘
```

**Non-goals:**
- an agent loop, tools, providers, context management or caching;
- sandboxing or security policy;
- live co-attach or rendering arbitrary TUIs inside Demi;
- Windows;
- tmux;
- a product for other people's subscriptions.

## 3. Architecture

```
 you ── demi (TUI) ─┐
        demi <cmd> ─┤
 director ─ demi-bridge (Pi ext, TS) ─┼─ JSON-RPC, unix socket ─ demid ─ registry (rusqlite)
          ─ demi mcp (stdio MCP) ─────┘                            │ adapters: pi | claude | acp
                                                                   │ workspaces: jj | git
                                                          demi shim × N (hold stdio, log records)
                                                                   │
                                                pi --mode rpc | claude -p stream-json | acp agent
```

| Crate | Owns | Depends on |
|---|---|---|
| `demi-protocol` | ACP schema types (`agent-client-protocol-schema`, pinned) re-exported for items/events/requests, plus Demi daemon API types and `SpawnSpec`; serde + schemars | no Demi crate |
| `demi-shim` | child supervision, seq log, control socket, flock | nix, tokio (`current_thread`), serde_json; no Demi crate (S2b: 565 lines) |
| `demi-adapters` | `pi/`, `claude/` (`codec.rs` pure, `driver.rs`), `fake/` scripted harness, `acp/` later | protocol |
| `demi-fake` | test-only scripted harness speaking Pi RPC from JSONL (Claude later) | protocol |
| `demi-daemon` | registry, router, lease, limits, result delivery, notifications, workspaces | protocol, adapters |
| `demi-render` | items → ratatui lines: pinned markdown/highlight/diff crates (S5b) + own glue: dense one-line tool rows, expand/collapse with hit-testing, diff view, `StreamingMarkdown` (full-document rendering with a conservative stable prefix), Mermaid via pinned `merman` (source fallback). No vendored code, no tokio or crossterm. | protocol |
| `demi-editor` | Helix-behaviour input widget: `helix-core` (pinned git tag `25.07.1`; it isn't published on crates.io) for buffer, selection, transaction, undo and motions; own keymap, mode machine, labels, soft wrap and widget. Helix types never leave its API. | — |
| `demi-tui` | app: tree, transcript, inbox, overlays, attach gestures | protocol, render, editor |
| `demi` | multicall binary: TUI, CLI, `daemon`, `shim`, `mcp` (rmcp) | all |
| `bridge/` (TS) | Pi package `demi-bridge`; types generated from protocol JSON Schema | Pi extension API |
| `fixtures/` | recorded harness sessions `fixtures/<harness>/<scenario>.jsonl` | — |

**Rules**
- Only `demi-adapters` knows harness wire formats. Render and TUI code see only `demi-protocol` types; the `demi-render` public input is normalized protocol data only. No crate depends on a model-provider SDK.
- Decode harness protocols tolerantly: unknown records become `raw` events and never crash anything. Every harness version bump reruns the codec fixture tests. Untested versions get a warning, never a refusal.
- Harness session files are the truth, and Demi never edits them. The registry is rebuildable metadata.
- One writer per session, enforced by the attach lease. No automatic replay or resume.
- Persist intent before external work: the agent row before the shim spawn, the workspace row before `jj workspace add`. Reconcile on daemon start. That is the full extent of the durability machinery.
- Every jj command Demi runs sets `--config snapshot.auto-update-stale=false`. Never delete a directory Demi didn't create.

## 4. Process model

**`demid`** is the only stateful coordinator.
- It owns the registry: agents, launches, workspaces, open requests, pending deliveries.
- It runs the adapters, routes commands and events, delivers results and polls stats.
- It has no UI.
- There is exactly one per user per host, enforced by a lock file plus the socket.
- The first `demi` client auto-spawns it, tmux-server style, with `setsid`. **No service-manager units** (systemd/launchd) and no OS-specific survival tricks (e.g. `loginctl enable-linger`). Reboot or logout ending agents is accepted; they come back `interrupted` (see Resume).

**`demi shim`** runs one per running agent. It is protocol-ignorant (the conmon pattern). S2 proved the pattern in Node; S2b's Rust port passes all 43 checks with no `cfg(target_os)` and type-checks for both Apple targets ([REFERENCE › S2b](REFERENCE.md#spike-findings)). Requirements:

| Concern | Requirement |
|---|---|
| Start | The shim `fork`s itself once. The foreground parent blocks on an O_CLOEXEC readiness pipe (`std::io::pipe`) and prints `ready <shim-pid> <child-pid> <sock>` (exit 0) or `error: …` (exit 1), so launchers get a synchronous, fail-closed start without polling. |
| Detach | The forked child calls `setsid()`, points stdio at `/dev/null`, ignores SIGHUP and SIGPIPE and sets umask 077. No `posix_spawn`. |
| Exclusivity | Non-blocking `flock(agentDir/shim.lock)` held for the shim's whole life: it prevents double spawns (the second shim exits with `error: … agent already has a live shim`) and doubles as the liveness probe. Stale sockets are unlinked only under the lock. |
| Child | Spawned with `process_group(0)` (its **own process group**, so signals reach grandchildren such as Pi's bash tool), stdin/stdout piped, stderr to `stderr.<launch>.log`. `pre_exec` restores the original umask and the default SIGHUP disposition for the harness. Every shim fd is CLOEXEC, so an orphaned harness never holds the lock or the readiness pipe. |
| Draining | Always read stdout (LF-only `read_until`), even with no client connected; Pi stalls on backpressure. The log file is the buffer; never backpressure the child. Clients copy record-aligned byte ranges straight from the file, so catch-up and live follow share one code path. stdin writes are unbuffered; commands are small. |
| Log | One log per launch, `events.<launch>.log`, in the format `<seq>\t<raw line>\n`, LF-only framing, seq from 1. On restart, rebuild a sparse offset index (every 256th record) and truncate a torn tail. No fsync: a host crash loses the tail, which means a lost turn, not corrupt state. |
| Socket | One path: `<runtime>/s/<agent-id>.sock`, mode 0600 in a 0700 owner-checked directory. One 103-byte limit on both OSes (sun_path is 104 on macOS); longer paths fail closed. Peer uid via tokio `UnixStream::peer_cred()`, which hides `SO_PEERCRED` vs `getpeereid` (no cfg in Demi code). |
| Protocol | LF-delimited JSON requests: `read{from}`, `write{line}` (rejected if it contains LF), `signal{sig, group?}`, `status` (includes the shim version), `close_stdin`, `ack_exit`. Output is multiplexed: log records start with a digit, while JSON replies and `{"event":"exit",…}` start with `{`. Exit is sent only after the client has caught up to the final seq. `signal{group:true}` stays valid after the child exits (the pgid can't be reused while members live); a single-pid signal is refused after exit. |
| Clients | One at a time. A new connection evicts the old one, so a hung daemon can't wedge an agent. |
| Exit | After stdout drains, flush an unterminated final line as a record, write `exit.<launch>.json` atomically (tmp + rename), and linger until `ack_exit` or a 24 h timeout (`--linger-secs`), then unlink the socket and exit. If grandchildren still hold stdout 5 s after the child exits, finalize anyway and stop logging. demid also sweeps exit files on startup. |

Measured (S2b, Linux): 1.5 MB idle RSS (1.7 MB after relaying a 2 MiB record), a 577 KB release binary, about 640k records/s ingest with no client, and a 182 MiB replay in 1.2 s.

`<runtime>` is `/tmp/demi-$UID` on both OSes (created 0700 and owner-checked; never `$TMPDIR`, which is too long on macOS). One convention, no OS branch.

**Detachment.**
- Daemon and shims are detached with `setsid` (via `nix`) and nothing else; no service managers.
- `setsid` does not leave a cgroup, so on Linux a detached process stays in the systemd unit it was launched from (S2c, systemd 258):

  | Launch context | Event | Shim and child |
  |---|---|---|
  | terminal in a `.scope` (GNOME/KDE default for apps) | terminal process dies, scope lingers while children remain | survive |
  | same | the scope is stopped (`systemctl --user stop`) | killed; no exit file, so the agent reads `interrupted` |
  | terminal run as a `.service` (some uwsm, app2unit, `systemd-run` setups) | terminal exits, cleanly or not | killed |

  There is no portable fix: only a Linux-only `systemd-run --user --scope` wrapper escapes the unit. The owner accepted the risk and chose **no Linux-only wrapper** (Q23); zmx's own daemon has the same exposure. On macOS a setsid'd child of Kitty.app should be reparented to launchd and survive app quit; this is unverified (Q28, §14 gap 23).
- Upgrading demid means restarting it, and the shims keep agents alive. Upgrading the shim or a harness means parking and relaunching the agent.

**Filesystem**

```
<runtime>/demid.sock, <runtime>/s/<agent-id>.sock        0700 dir, 0600 sockets
<runtime>/zmx/                                          Demi's own ZMX_DIR (§8)
~/.local/state/demi/
  demi.db                                               registry (SQLite, WAL)
  agents/<agent-id>/
    shim.lock
    events.<n>.log  stderr.<n>.log  exit.<n>.json       per launch n
    launch.<n>.json                                     argv, env keys (no secret values), cwd
    attach.<n>.exit  session-trace.<n>.jsonl            attached launch n (§8)
    mcp.json                                            generated Claude MCP config, if any
~/.local/share/demi/pi-sessions/<agent-id>/             Pi --session-dir; never auto-deleted
~/.local/share/demi/workspaces/<repo-slug>/<ws-id>/     isolated workspaces
```

Paths come from `etcetera`'s XDG base strategy on both OSes (never `dirs`, which returns `~/Library` on macOS). Claude session files stay where Claude keeps them. Demi records a `SessionRef` and passes it explicitly on every launch. For Pi, Demi chooses the file before spawn: `pi-sessions/<agent-id>/<agent-id>.jsonl` (§6).

**Lifecycles**
- **Spawn:**
  1. insert the agent row (`starting`) with its precomputed `SessionRef` (Pi file path; Claude fresh `--session-id`), and the launch row;
  2. prepare the workspace;
  3. write `launch.<n>.json`;
  4. start the shim with the adapter's `LaunchPlan` and wait for its `ready` line;
  5. handshake (Pi `get_state`; Claude `initialize`, with capabilities taken from the first `system/init`);
  6. send the task;
  7. move the agent to `running`.

  A Pi session file doesn't exist until the first prompt's user message completes, so park, hydrate and attach treat a missing file as an empty transcript.
- **Daemon restart:**
  - For each live shim (lock held), reconnect and replay from `last_seq + 1`. Replay is at-least-once, so consumers dedupe by `(launch, seq)`, and `last_seq` is persisted after processing.
  - For each dead shim, mark the agent `exited` (an exit file exists) or `interrupted` (none exists).
  - Nothing is resumed automatically.
- **Resume** (per agent, or **Resume all** from the TUI/CLI). Applies to `interrupted` agents (host sleep/reboot/logout, shim or harness crash):
  1. Relaunch the harness headless on the agent's `SessionRef` (Pi `--session <file>`, Claude `--resume <id>`). Respect `maxRunning`, queueing the rest. Directors first, then workers by last activity.
  2. If the agent was **mid-turn** when interrupted (last status thinking/tool/compacting/retrying), send a resume message with `origin: demi`. Default text (configurable): *"Demi: your previous turn was interrupted ({reason}, {time}); this was not a rejection of your last action. Re-check the current state (files, workspace, running processes) before repeating any side effect, then continue the task."* (After an interrupt, Claude treats the cut-off tool call as a user rejection and won't retry it unprompted, S4. A Pi session closed with a dialog pending ends in a tool call with no result; Pi reopens it, S3.)
  3. If it was **idle**, only relaunch. If it was **waiting on a request**, that request can't be restored (the harness dialog died with the process), so mark it `expired` and send the resume message, which makes the agent ask again if it still needs to.
  4. Never resume automatically. Never replay a recorded command.
- **Shim killed, child alive:** the child gets EOF on stdin and shuts down, leaving no exit file. The agent becomes `interrupted` and is never respawned automatically.
- **Park:**
  1. settle, or interrupt;
  2. cancel open requests (Pi: `extension_ui_response{id, cancelled:true}` per open dialog, the only cancel Pi has; Claude: `interrupt` makes the CLI send `control_cancel_request`);
  3. close stdin;
  4. the shim reaps the child;
  5. the agent becomes `parked` and keeps its `SessionRef`.

  The next `send` relaunches it. Parking is for memory only (idle RSS: Pi about 165 MiB, Claude about 255 MiB). Pi doesn't warm the cache while idle by default (S3), so cache spend is no reason to park. Idle workers park after 20 minutes; directors never auto-park (Q29).
- **Failure semantics:** a crash mid-turn is lost work, not corrupt state, and the recovery is to send another message. There is no effect ledger and no exactly-once machinery: tool side effects are the harness's business.

## 5. Daemon API

**Transport.** JSON-RPC 2.0 over `<runtime>/demid.sock`, framed as LF-delimited JSON (split only on LF).
- The first call is `hello{client, protocol_version}`, which returns `{daemon_version, protocol_version, capabilities}`.
- Schemas live in `demi-protocol`. schemars exports them as JSON Schema, from which the TS types are generated.
- Trust: same user and same host. The only access control is socket mode plus a peer-uid check. There is no authentication.

```
hello(client, protocol_version) -> DaemonInfo
daemon.status() -> {agents, running, shims, uptime_ms, rss?}     daemon.shutdown(park: bool)
agents.list(filter?) -> [AgentRow]          agents.get(id) -> AgentDetail  (row + profile + launch + workspace + open requests)
agents.spawn(SpawnSpec) -> {id, workspace_id?}       returns at once; lifecycle starting|queued
agents.send(id, text, images?, mode: auto|steer|follow_up|new = auto, origin: human|director) -> {disposition}
agents.interrupt(id, cancel_queued?)        agents.stop(id, mode: park|kill)      agents.resume(id)
agents.remove(id, workspace: keep|forget)   agents.compact(id, instructions?)     agents.commands(id) -> [Command]
agents.configure(id, model?, thinking?, mcp?: [name], permission_mode?)
agents.adopt(harness, session_ref, cwd, name?) -> {id}                               (Later)
transcript.get(id, before?: ItemId, limit?) -> [TranscriptItem]
events.subscribe(ids: [id] | all, kinds?) -> {subscription_id}
   notifications: event{agent_id, seq, event: AgentEvent}, row{AgentRow}
events.unsubscribe(subscription_id)
requests.list(agent_id?) -> [InteractionRequest]        requests.respond(request_id, InteractionResponse)
attach.begin(id, if_busy: wait|interrupt) -> {argv, cwd, env, zmx_session}         attach.status(id) -> LeaseState
workspaces.list(repo?)   workspaces.diff(id, stat?) -> String   workspaces.forget(id, delete_dir: bool)
profiles.list() -> [Profile]                mcp.catalog(cwd) -> [{name, transport, source}]
```

`mode: auto` means `steer` when the agent is busy and a new turn when it is idle.

```rust
struct SpawnSpec {
    task: Option<String>,                 // None = idle agent (e.g. a director)
    name: Option<String>, role: Role,     // Director | Worker
    parent_id: Option<AgentId>,           // filled by bridge/mcp from DEMI_AGENT_ID
    profile: Option<String>, harness: Option<HarnessId>, model: Option<String>, thinking: Option<String>,
    cwd: PathBuf,
    workspace: Option<WorkspaceReq>,      // Isolated{base} | Shared | Join(WorkspaceId)
    mcp: Option<McpSel>,                  // Names(Vec) | Inherit | None
    mcp_snapshot: Option<String>,         // the director's snapshot, passed by the bridge
    permission_mode: Option<String>,
    env: BTreeMap<String, String>,        // non-secret extras
    limits: Option<Limits>,               // max_turns, budget_usd
}
struct AgentRow {
    id, name, role, parent_id: Option<AgentId>, depth: u8, harness: HarnessId, model: Option<String>,
    cwd, workspace_id: Option<WorkspaceId>, host: Option<String>,   // host reserved for SSH; always None
    lifecycle: Lifecycle,     // Queued|Starting|Running|Parked|Stopped{reason: RateLimited{resets_at?}|User}|Attached|Exited|Interrupted|Failed
    status: RunStatus,        // live, from events (§7)
    usage: Option<UsageSnapshot>, open_requests: u32, subagents_running: u32,
    last_activity: Option<(Timestamp, String)>, diffstat: Option<(u32 /*files*/, u32, u32)>,
}
```

**Agent environment** (headless and attached launches alike):
- `DEMI_AGENT_ID`;
- `DEMI_PARENT_ID`, if there is a parent;
- `DEMI_DEPTH`;
- `DEMI_SOCKET`;
- `DEMI_HEADLESS=1`, on headless launches only (read only by Demi's own `demi-bridge`; the owner's other extensions get no Demi-specific code, Q12);
- `DEMI_SESSION_TRACE=<agentDir>/session-trace.<n>.jsonl`, on attached Pi launches only (§8).

Claude launches strip every inherited `CLAUDE*` variable first: a Demi started from inside Claude Code would otherwise pass `CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION` and others, and the child then stops saving its transcript (S4).

The bridge and `demi mcp` use these variables to attribute `dispatch` calls, so nesting needs no registration step. The generated Claude `mcp.json` sets them explicitly in the `demi` server's `env` rather than relying on inheritance.

**Registry** (SQLite, WAL; `meta.schema_version`; an unknown version means a fresh database: no migrations, the old file is renamed aside and never deleted).

```sql
agents(id TEXT PK /*ULID*/, name TEXT UNIQUE /*w1, w2… allocated per daemon, never reused*/, role, parent_id, depth,
       harness, profile, model, thinking, cwd, workspace_id, host /*NULL*/, session_ref JSON,
       lifecycle, run_status, last_status_before_interrupt, mcp JSON, spec JSON, created_at, updated_at)
launches(agent_id, n, shim_sock, shim_pid, child_pgid, started_at, last_seq, exit JSON, PK(agent_id, n))
workspaces(id PK, repo_root, path, vcs, mode, owned, jj_name, base, git_branch, state, created_at)
requests(id PK, agent_id, launch_n, native_id, kind, payload JSON, state /*open|answered|cancelled|expired*/, created_at)
deliveries(id PK, worker_id, director_id, turn, payload JSON, state /*pending|delivered|claimed*/, created_at)
usage(agent_id, at, snapshot JSON)        -- latest per agent is enough for the tree; keep history for cost
```

**Config.** `$XDG_CONFIG_HOME/demi/config.toml` (default `~/.config/demi/config.toml`). State, data and runtime paths follow the XDG variables on **both** OSes (`~/.local/state/demi`, `~/.local/share/demi`), not `~/Library`, so there's one convention and no OS branch. Keys: `limits.{max_running, per_account, writers_per_repo, max_depth}`, `park.idle_minutes`, `workspaces.root`, `workspaces.default_base` (`trunk()`), `resume.message`, `logs.retention_days` (30), `keymap.*`, `theme`, `notify.{desktop, bell}`, `harness.<id>.{command, extra_args}`. Profiles stay in `~/.pi/agent/agents/*.md`.

**Log retention.** Per-launch logs are kept until `agents.remove`, or `logs.retention_days` after the launch exits. Directories are 0700. Hydration prefers the logs. When a launch's log is missing or pruned, or the agent was attached for some turns (the registry records attached intervals), it falls back to the harness (§6).

**Snapshot then subscribe.** Every event carries `(agent_id, launch, seq)`. `transcript.get` returns `{items, cursor: (launch, seq)}`, and `events.subscribe(ids, since: cursor)` replays from that cursor out of demid's bounded per-agent ring (last 10k events), falling back to the shim log. Clients dedupe by cursor. After a daemon restart, clients reconnect and resubscribe from their last cursor.

**Start race and version skew.**
- A client connects to `<runtime>/demid.sock`. If that fails, it takes `flock(<runtime>/demid.lock)`, re-checks, then spawns `demi daemon` and waits for the socket. The daemon holds that lock for its whole life, so concurrent clients can't start two daemons. A stale socket with no lock holder is unlinked.
- `hello` compares `protocol_version`. On a mismatch the client exits, offering `demi daemon restart`, which parks nothing: shims survive and the new daemon reconnects. A shim reports its own version in `status`; a protocol-incompatible shim is left to finish, and its agent is relaunched on the next park.

**Result delivery** (`deliveries` table, at-least-once).
- A settled worker turn inserts one `pending` row. That includes autonomous Claude turns that Demi didn't start (a background Bash or Agent finishing, §6). A pending `wait` that covers the worker returns it and marks it `claimed`.
- Otherwise demid delivers pending rows to an idle director as **one batched message** (`<agent-result>` blocks in turn order), or as a single `follow_up` when the director is busy. Rows are marked `delivered` after the harness accepts the message.
- A crash between accept and mark can deliver twice. Each block carries `id` and `turn`, and the director prompt says to ignore repeats.
- When the director is attached, a live bridge (`hello{client:"bridge", agent_id}`) receives `deliveries.claim` pushes. Without a live bridge, rows wait for the lease to return.

**Notifications.** The TUI does the bell and the kitty title badge. demid sends desktop notifications through `notify-rust` using the environment captured from the first TUI client's `hello` (`DISPLAY`/`WAYLAND_DISPLAY`/`DBUS_SESSION_BUS_ADDRESS` on Linux; macOS needs none). If there's no desktop session, it skips desktop notifications silently and logs it once.

## 6. Adapters

An adapter is a pure codec plus a small driver, so almost everything can be tested from fixtures with no processes running.

```rust
enum HarnessId { Pi, Claude, Acp(String) }
enum SessionRef { Pi { session_file: PathBuf }, Claude { session_id: Uuid, cwd: PathBuf }, Acp { agent: String, session_id: String, cwd: PathBuf } }
struct LaunchPlan { argv: Vec<String>, cwd: PathBuf, env: BTreeMap<String,String>, files: Vec<GeneratedFile>, session_ref: SessionRef }
enum AgentCommand { Send{text, images, mode, origin}, Interrupt{cancel_queued}, Compact{instructions}, SetModel(String),
                    SetThinking(String), Respond{request_id, response: InteractionResponse}, GetCommands, Close }

trait HarnessAdapter {
    fn id(&self) -> HarnessId;
    fn capabilities(&self) -> &Capabilities;
    fn plan(&self, spec: &ResolvedSpawn) -> LaunchPlan;                          // pure
    fn decode(&self, st: &mut CodecState, record: &[u8]) -> Vec<AgentEvent>;     // pure reducer
    fn encode(&self, st: &mut CodecState, cmd: &AgentCommand) -> Vec<Vec<u8>>;   // pure; allocates correlation ids
    fn interactive(&self, r: &SessionRef, ctx: &AttachContext) -> LaunchPlan;     // pure; attach handoff
    async fn handshake(&self, io: &mut ChildIo) -> Result<SessionInfo>;          // Pi get_state | Claude initialize
    async fn poll_stats(&self, io: &mut ChildIo) -> Result<UsageSnapshot>;       // Pi get_session_stats | Claude get_context_usage
    async fn hydrate(&self, r: &SessionRef) -> Result<Vec<TranscriptItem>>;
}
struct Capabilities {   // drives the UI: features degrade, never break
    steer: bool, follow_up: bool, interrupt: bool, compact: Compact /*Instructions|Plain|No*/,
    stats: (bool /*context*/, bool /*cache*/, bool /*cost*/), interactions: Vec<RequestKind>,
    mcp_scoping: McpScoping /*PiExtSnapshot|StrictConfigFile|AcpSession|No*/,
    set_model: bool, thinking: bool, commands: bool, attach: bool,
}
```

| | Pi (`pi --mode rpc`), verified in S3 | Claude Code (`claude -p` stream-json), verified in S4 |
|---|---|---|
| Launch | `pi --mode rpc --session <D>/<agent-id>.jsonl --session-dir <D>` + profile flags, with `D = ~/.local/share/demi/pi-sessions/<agent-id>`. Pi uses exactly that path even if neither file nor dir exists, so no read-back is needed; `--session-dir` keeps `/new` and `/clone` inside D. | `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --session-id <uuid>` (later `--resume <uuid>`), `--mcp-config <file> --strict-mcp-config`, and always an explicit `--permission-mode` (the owner's settings default to `auto`). Env: strip `CLAUDE*`, set `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`. Never `--bare` (it ignores subscription OAuth). Don't send `initialize.supportedDialogKinds` until Demi renders one (absent = fails closed). |
| Send | Always `prompt{message, streamingBehavior}`: `"steer"` for steer/auto, `"followUp"` for follow-up. Pi ignores it when idle (disposition `started`) and errors when busy without it. Never use the `steer`/`follow_up` commands on an idle agent: they queue without starting a run. | user message with Demi's `uuid`: `priority:"next"` (steer) / `"later"` (follow-up), `origin:{kind:"human"}` for human input. Never `"now"`: it backgrounds the running Bash and preempts. `cancel_async_message` withdraws a queued message. |
| Receipts | `prompt` disposition; `queue_update{steering[], followUp[]}` carries the full queue text | `command_lifecycle{command_uuid, state: queued→started→completed\|cancelled}` per message, keyed by Demi's uuid |
| Interrupt | Cancel every open dialog (`cancelled:true`), then `clear_queue`, then `abort`. `abort` alone neither cancels a pending dialog (its response never arrives) nor runs queued follow-ups (they wait for the next prompt). The cleared texts go back into the input box. | control `interrupt{cancel_queued?}` → `{still_queued, cancelled?}`; queued messages run next unless cancelled. A pending `can_use_tool` gets `control_cancel_request`. One `ctrl+c` keeps the queue, two cancel it (§12). |
| Stats | `get_session_stats` (context %, cache, cost); answers mid-turn in about 1 ms | `result.usage`/`modelUsage` per turn; `get_context_usage{detail:"summary"}` (about 20 KB, so poll at turn ends and on demand, not on a timer); `rate_limit_event` after each API response; `get_usage` only tolerantly (`limits[]`, `rate_limits.five_hour\|seven_day`; network call, unstable) |
| Status | `agent_settled{aborted}` is the edge (`agent_end` arrives in the same millisecond; drop or trim it); `get_state.isStreaming` | `session_state_changed` idle / running / requires_action drives `RunStatus`, not Demi's own sends: the CLI starts **autonomous turns** when a background Bash or Agent finishes (`result.user_message_uuids: null`), and stays `running` across queued turns. `requires_action` preceded every `can_use_tool`. |
| Compact | `compact{customInstructions}` | `/compact` prompt; `compact_boundary` |
| Questions | `extension_ui_request` select/confirm/input/editor. An optional `timeout` (ms) makes Pi auto-resolve the dialog with no close event (Pi docs; carried as `_meta.demi.timeoutMs`); replies to unknown ids are silently ignored. | `can_use_tool` (permissions and AskUserQuestion); `control_cancel_request` withdraws one; late answers are ignored. `elicitation`, `request_user_dialog` unexercised. |
| MCP | owner's `mcp` extension snapshot env | strict config file: drops project, claude.ai connector and plugin MCP servers; runtime `mcp_set_servers`/`mcp_toggle` |
| Attach | `pi --session <file> --session-dir <D>` plus the session-trace hook (§8) | `claude --resume <id>` from the recorded cwd; the first interactive run in a never-trusted cwd shows Claude's trust prompt (§8) |
| Hydrate (no usable log) | brief `pi --mode rpc --session <file> --no-extensions` → `get_messages` → close (Pi interprets its own tree); a missing file is an empty transcript | parse `~/.claude/projects/<encoded cwd>/<id>.jsonl` with the leaf-walk recipe in [REFERENCE › Claude sessions](REFERENCE.md#claude-code-headless-v21310) |
| Session lock | none; the lease enforces it | none; the lease enforces it. A second writer **forks** the `parentUuid` tree inside the file and the next resume follows the newest leaf. Before every resume or attach, check `claude agents --json` for another process on the session id and refuse with a notice. |

ACP (later) maps `session/prompt`, `session/cancel`, `session/update`, `session/request_permission` and `elicitation/create` almost one-to-one onto §7. It has no steer or follow-up, and MCP is passed through `session/new.mcpServers`. The `attach` capability depends on the agent.

**Codecs** are reducers. They keep just enough state to reassemble streaming content: open message id, tool-argument buffers and block indexes.
- **Pi:**
  - `message_update.assistantMessageEvent` deltas become `item.delta`;
  - tool execution events become tool items;
  - `agent_settled` becomes `status idle`;
  - `compaction_*` events become compaction items;
  - `extension_ui_request` becomes `interaction.open`, or notice / widget / statusline events; a `setStatus` with no text clears its key;
  - `agent_end` payloads over a size cap are dropped;
  - the `message_end` with `role:"system"` that opens a session's first run is hidden;
  - `stopReason:"error"` followed by `agent_settled{aborted:true}` is an interrupted turn, not an error.
- **Claude:**
  - `stream_event` deltas become `item.delta`;
  - `assistant`/`user` messages become finalized items;
  - `tool_use`/`tool_result` blocks become tool items, nested by `parent_tool_use_id`;
  - `result` becomes usage and a turn boundary (status comes from `session_state_changed`);
  - `control_request can_use_tool` becomes `interaction.open`, and `control_cancel_request` becomes `interaction.close{Cancelled}`;
  - echoed `control_response`s whose `request_id` isn't the CLI's (Demi's own replies, echoed with `--replay-user-messages`) are ignored;
  - a turn started by `system/task_notification` is an ordinary turn whose user item has `origin: Harness`.
- **Claude implementation:** own serde types, about 500 lines, modelled on the TS SDK's exported `SDKMessage` and control types, with `#[serde(other)]` and an unknown-record → `raw` fallback. The community crates are reference only.
- **Codec duties found in S1:**
  - Claude's Edit result has no diff, so compute a snippet-relative one from `old_string`/`new_string`, or use `structuredPatch` when it is present.
  - Make paths cwd-relative.
  - Strip Read's `cat -n` gutter.
  - Always close tool items, even on interrupt.
- **Pi driver requirements** (from the owner's `subagent/rpc.ts`, confirmed in S3):
  - LF-only framing;
  - an 8 MiB record cap;
  - skip huge `agent_end` payloads;
  - keep a stderr tail;
  - escalate TERM → KILL on shutdown.

**Tool classification.** The table below is data, not code. Unknown tools fall back to the generic compact row.

| ToolKind | Pi | Claude Code |
|---|---|---|
| read | `read`, `ls` | `Read`, `LS` |
| search | `grep`, `find` | `Grep`, `Glob` |
| edit | `edit`, `write` (`oldText`/`newText`) | `Edit`, `MultiEdit`, `Write` (`old_string`/`new_string`) |
| execute | `bash` | `Bash`, `BashOutput`, `KillShell` |
| fetch | `web_fetch`, `web_search` | `WebFetch`, `WebSearch` |
| delegate | `subagent` (owner ext) | `Task` / `Agent` |
| todo | `todo` | `TodoWrite` |
| mcp | `mcp` proxy (unwrap `invoke-tool` to the real name) | `mcp__server__tool` |
| question | `ask_user_question` | `AskUserQuestion` |

**Hydration.** For sessions Demi ran, rebuild the transcript from the retained shim logs if they cover the whole session (open-questions default: Claude history). Otherwise use the harness path in the table. Turns made while attached are never in shim logs, so the transcript re-hydrates from the harness after every attach. While Pi is running, `get_messages` is also available. See the log-retention gap in §14.

**Testing.**
- Codec tests replay `fixtures/<harness>/*.jsonl` and snapshot the normalized events. Recording fixtures needs the owner's authorization.
- A scripted fake harness (spirit: the owner's `subagent/fake-rpc.ts`) speaks the Pi and Claude protocols for shim, daemon and attach tests, with no network or credentials.

## 7. Normalized vocabulary

Every layer above the adapters speaks this vocabulary: the daemon, clients, renderer and bridge. It is ACP `session/update`-shaped and extended with steering, stats, widgets and compaction. **Owner (default R): use the ACP schema types.** `demi-protocol` depends on `agent-client-protocol-schema =1.12.0` (types only, serde + schemars; not the `agent-client-protocol` connection runtime) for transcript items, live updates (`SessionUpdate`: message/thought chunks, `ToolCall`/`ToolCallUpdate` with `ToolKind` and `Diff`, `Plan`, `UsageUpdate{used, size, cost}`, `AvailableCommandsUpdate`, `SessionInfoUpdate`), permission requests and elicitation forms (including multi-select). Demi-only data (agent rows, lifecycle, leases, daemon API) stays Demi types. Fields ACP lacks (cache-hit %, compaction/retry status, steering origin, subagent counts, widgets) ride in ACP `_meta` under a `demi` key. Unstable ACP features stay off unless needed. The enums below are the **conceptual** vocabulary; M1 re-expresses each as an ACP type plus `_meta`, and the renderer consumes ACP types.

```rust
enum TranscriptItem {                      // each has id: ItemId (harness id when available), at: Timestamp
    User      { text, images: Vec<ImageRef>, origin: Origin /*Human|Director|Demi|Harness*/ },  // Harness: autonomous turn
    Assistant { blocks: Vec<Block /*Text{markdown}|Thinking{text, redacted}|Image(ImageRef)*/>, model: Option<String> },
    Tool      { parent_tool_id: Option<ItemId>, name, kind: ToolKind, title /*"edit src/a.ts"*/, input: Json,
                locations: Vec<(PathBuf, Option<u32>)>, status: ToolStatus /*Pending|Running|Done|Failed|Cancelled*/,
                output: Vec<ToolOut /*Text|Markdown|Diff{path, old?, new}|Terminal{text, exit_code?}|Image*/>, ended_at: Option<Timestamp> },
    Plan      { entries: Vec<(String, PlanStatus /*Pending|InProgress|Done*/)> },   // Pi todo, TodoWrite, ACP plan
    Compaction{ summary: Option<String>, tokens_before: Option<u64> },
    Notice    { level: Info|Warn|Error, text, source: Harness|Extension|Demi },
    Turn      { usage: Option<UsageDelta>, stop_reason: Option<String> },           // turn boundary
}
enum ToolKind { Read, Search, Edit, Execute, Fetch, Delegate, Todo, Mcp, Question, Other }

enum AgentEvent {                          // live stream; never stored as-is
    ItemStart(TranscriptItem), ItemDelta { id, block: u32, text: Option<String>, args_json: Option<String> },
    ItemUpdate(TranscriptItem), ItemEnd { id },
    Status { status: RunStatus, detail: Option<String> }, Usage(UsageSnapshot),
    Widget { key, lines: Option<Vec<String>> },          // Pi setWidget (e.g. todo)
    StatusLine { key, text: Option<String> },            // Pi setStatus
    InteractionOpen(InteractionRequest), InteractionClose { request_id, outcome: Answered|Cancelled|Expired },
    Commands(Vec<Command /*name, description, source*/>), Raw(Json),                // Raw: debug pane only
}
enum RunStatus { Starting, Idle, Thinking, Tool, WaitingInput, Compacting, Retrying, RateLimited, Error }
struct UsageSnapshot { input, output, cache_read, cache_write: u64, cost_usd: Option<f64>,
    context: Option<{ used: Option<u64>, window: u64, percent: Option<f32>, auto_compact_at: Option<u64> }>, model, at }
```

The registry stores the latest `UsageSnapshot` and status for each agent. Transcripts are served by hydration plus the live stream. Demi keeps no second copy of conversations.

**Interaction requests** form one inbox across all agents.

```rust
struct InteractionRequest {
    id, agent_id, created_at, kind: RequestKind,   // Select|Multiselect|Confirm|Input|Editor|Permission|Questionnaire|Form
    title, body: Option<Markdown>,
    options: Vec<{id, label, description?, preview?}>,
    questions: Vec<{id, header?, question, multi: bool, options: Vec<{label, description?, preview?}>}>,  // AskUserQuestion
    schema: Option<Json>,                          // elicitation form
    tool: Option<{name, input: Json, title?}>,     // permission context
    native_id: String,                             // Pi ui-request id | Claude request_id; for the reply
    timeout_ms: Option<u64>, answerable_by: Human | HumanOrDirector,
}
enum InteractionResponse { Select(opt), Multiselect(Vec<opt>), Confirm(bool), Text(String) /*input|editor*/,
    Permission { decision: Allow|AllowAlways|Deny, message?, updated_input? },
    Questionnaire(BTreeMap<qid, Vec<String>>), Form { action: Accept|Decline, content? }, Cancel }
```

| Source | Becomes |
|---|---|
| Pi `extension_ui_request` select/confirm/input/editor | the same kind. The `ask_user_question` RPC fallback arrives as a sequence shown in order: a select whose options read `"1. red — Choose red."` plus `"Type something."` (which leads to an input), and multi-select as an input with numbered options in the title and placeholder `"1,3"`. |
| Claude `can_use_tool` (an ordinary tool) | Permission |
| Claude `can_use_tool` for `AskUserQuestion` | Questionnaire; the answers go back in `updatedInput` |
| Claude `elicitation`, ACP `elicitation/create` | Form |
| ACP `session/request_permission` | Permission |

Open requests:
- persist in the registry and survive daemon restarts;
- set the agent to `WaitingInput`;
- raise a notification;
- never expire on a timer (owner, Q10/Q35); the parent answers or escalates, and the owner can always answer;
- close as `Cancelled` when the harness withdraws them (Claude `control_cancel_request`) or Demi cancels them on interrupt, park or attach; an answer that arrives afterwards is ignored by the harness and shows as `expired`.

Any agent's parent may answer its requests; there is no `Human`-only marking (owner, Q35). Requests decode as ACP `RequestPermissionRequest` or form `CreateElicitationRequest` (`demi_protocol::interaction`); the struct sketch above is conceptual.

## 8. Attach

Neither harness can attach a TUI to a running headless process, and neither locks its session file. Each agent therefore has one **control lease**: at any moment exactly one process drives the session.

```
headless ─attach.begin─▶ releasing ─child exited─▶ attached ─TUI exited─▶ resuming ─▶ headless
```

| State | Behaviour |
|---|---|
| releasing | If the agent is busy, the client chose `wait` (the default) or `interrupt`. Open requests are cancelled (§4 Park), and the human is shown that. Then stdin is closed and the shim reaps the child. |
| attached | demid creates the zmx session and watches it; the client only attaches (commands below). The launch uses the same env as headless (MCP snapshot, `DEMI_*`, profile flags), minus `DEMI_HEADLESS`, plus `DEMI_SESSION_TRACE` for Pi. The human can detach (`ctrl+\`) and come back; detaching doesn't end the lease, so there is no `attach.end`. Demi shows the agent as `attached`, and the transcript comes from tailing the session file (message granularity). This is the only time Demi tails files. |
| resuming | When the interactive process exits, Demi settles the `SessionRef` (drift rules below), relaunches headless and re-hydrates. |
| crash while attached | On reconcile, a session labelled `demi_agent=<id>` in `zmx list` is still attached; a missing one returns the agent to `parked`. |

**zmx contract** (zmx 0.8.1, verified in S3). Every call runs with `ZMX_DIR=<runtime>/zmx` (short, and keeps Demi's sessions apart from the owner's) and with `ZMX_SESSION` **unset**: when Demi itself runs inside zmx, an inherited `ZMX_SESSION` makes `attach` try to switch the current client, and it fails.

| Step | Command |
|---|---|
| create (demid) | `zmx attach --labels demi_agent=<id> demi-<id> sh -c '<argv…>; echo $? > <agentDir>/attach.<n>.exit' </dev/null`: no `--`; the client returns 0 at once and the harness keeps running in a zmx PTY. The exit-code wrapper is proposed, not yet run. |
| attach (TUI) | `zmx attach demi-<id>` in the foreground (`space a`), or in a kitty tab (`space A`). `ctrl+\` detaches: the client exits 0 and the session survives. |
| exit watch (demid) | The session disappears within about 1 s of the harness exiting. `zmx wait demi-<id>` blocks until then but exits 1 ("disappeared before completing") and loses the exit code, hence the wrapper file; polling `zmx list` also works. `zmx history` is gone after exit (only `$ZMX_DIR/logs/demi-<id>.log` remains). Don't use `zmx run`: it types into a login shell that outlives the harness. |

**Session drift while attached.**
- **Pi:** `/clone` writes a new file in `--session-dir` at once (`parentSession` = the old file); `/new` switches to a new file that appears only after its first message. The attached launch loads `demi-bridge`'s session-trace hook (M1 ships just this part of the bridge), which appends Pi's `session_start{reason, previousSessionFile, sessionFile}` and `session_shutdown` events to `DEMI_SESSION_TRACE`. At exit, the new `SessionRef` is the last `session_start.sessionFile`, or unchanged if that file doesn't exist (a `/new` with no message). Without a trace, take the newest `*.jsonl` in D modified after attach start that has a non-empty message entry; otherwise keep the old ref and warn. Show a notice ("session changed while attached: new/clone/resume"). A `/resume` into a file outside D is caught only by the trace. `/tree` moves inside one file change what the headless child continues from, so the view re-hydrates.
- **Claude:** `/resume` or a fork while attached changes the session id. Detection is unverified (§14 gap 3).

**Claude hazards.**
- Resume from the recorded cwd: session ids are namespaced per project dir, and reusing `--session-id` in the same cwd fails with "already in use".
- `-p` does not ask for or record workspace trust, so interactive attach may show Claude's trust prompt. The original session's follow-up probes observed that trust on a **parent** covers its children, that `--trust-workspace` is rejected by the main CLI, and that `CLAUDE_BG_WORKSPACE_TRUSTED` has no effect on interactive trust; these probes do not establish that no other pre-trust mechanism exists. **Headless workers never see the dialog:** `claude --help` states it is skipped in non-interactive mode (`-p` or non-TTY stdout). It appears only when attaching. Owner (Q34): no setup command (too much friction); prefer launching with trust disabled, otherwise prompt the user and write the file. No interactive skip flag exists (above), so **proposal:** before an attach, Demi reads `~/.claude.json`; if neither the cwd nor an ancestor is trusted, it asks once in the TUI ("Trust <workspaces root> for Claude?") and on yes writes that root's `hasTrustDialogAccepted: true` (re-read, then atomic replace; covers every workspace under it). On no, attach anyway and let Claude's own dialog appear. Hazard: running Claude processes rewrite `~/.claude.json`, so a concurrent write can be lost; re-check after writing. Shared-mode agents use their repo's existing trust. Demi writes `~/.claude.json` only after this explicit yes.
- A second writer forks the session silently (§6), so attach and resume both check `claude agents --json` first.

Unicode box drawing survives zmx byte-exact (S5). Kitty graphics after a reattach, and closing the terminal while a client is attached, are untested.

Live attach would need one of: an upstream feature that connects a TUI to a running RPC process (it doesn't exist); running every agent in a PTY and screen-scraping it, which loses structure; or Demi owning terminal emulation. All three are rejected. Steering and answering without attaching cover most reasons to attach.

## 9. Workspaces

A workspace is a separate entity from an agent. Several agents can share one (an implementer and a reviewer), and a workspace outlives its agents until it is landed.

```rust
struct Workspace { id, repo_root: PathBuf, path: PathBuf, vcs: Jj|Git|None, mode: Isolated|Shared,
    owned: bool,                                   // Demi created the dir => Demi may delete it
    jj: Option<{workspace_name /*demi-<id>*/, base_change}>, git: Option<{branch, base_commit}>,
    state: Active|Review|Landed|Abandoned|Forgotten }
```

| Task shape | Default mode |
|---|---|
| writes code, possibly alongside other writers | isolated |
| read-only (scout, review, research) | shared, with no workspace |
| "continue in w3's workspace" | join |
| directory is not a repo | shared, with a warning badge |

The profile sets the default, and the dispatcher or human can override it.

**jj** (colocated git + jj counts as jj; detected with `jj root`):

| Operation | Command or behaviour |
|---|---|
| Create | `jj --config snapshot.auto-update-stale=false workspace add --colocate --name demi-<id> -r <base> <path>`. **Colocated by default** (owner, default F): the central workspace is also a real git worktree with `.git`, for tools that expect worktrees. Verified on jj 0.46.0 in a disposable repo: `--colocate` at a path outside the repo creates the git worktree (`git worktree list` shows it), and `jj workspace forget` removes it. Applies to git-backed repos. `<base>` defaults to **`trunk()` of the target repo**. Dispatch runs across every repo on the machine, so the caller's directory is irrelevant. The dispatcher (or human) may pass any revset per dispatch. |
| Observe | The revset `<base>..demi-<id>@`. Diffstat goes in the row; the full diff opens in hunk or `jj diff`. |
| Land | **Owner only (Q14):** merging into trunk is the owner's job, done with jj; Demi has no land action (Q37). Directors may create workspaces as needed. Conflicts are reported as jj conflicts, and resolving them is a dispatchable task. |
| Forget | `jj workspace forget demi-<id>`. Delete the directory only if `owned`, and only after confirmation when it has unlanded changes. Never automatic after landing. |
| Stale | Surface the stale state and offer `jj workspace update-stale`. Never run it while the agent is mid-turn. |
| Concurrency | The op log merges concurrent operations. Never point two writers at one change. |

**git fallback** (thinner; open question: git-only repos):
- create: `git worktree add -b demi/<id> <path> <base>`;
- observe: `base..demi/<id>`;
- land: owner only;
- forget: `git worktree remove`.

Claude is started *in* Demi's workspace directory; Demi never uses `claude -w`. Routing Claude's `WorktreeCreate`/`WorktreeRemove` hooks to jj is not in the MVP (open-questions default: Claude's `WorktreeCreate` hooks; contract in REFERENCE). Build caches are a per-repo opt-in env, such as `CARGO_TARGET_DIR` (open-questions default: build caches).

## 10. Profiles and capabilities

Demi doesn't implement capabilities. It **chooses a loadout** (model, tools, MCP servers, skills, permission posture) and passes it at launch, so contexts stay lean and caches stay warm.

**Profiles** reuse the owner's `~/.pi/agent/agents/*.md`. The `subagent` extension ignores keys it doesn't know.

```yaml
name: implementer            # existing keys: name, description, model, thinking, tools (Pi allow-list)
model: anthropic/claude-sonnet-4-6
thinking: medium
tools: read, edit, write, bash, grep, find, ls, todo
harness: pi                  # Demi keys: pi | claude | acp:<id>
workspace: isolated          # isolated | shared | inherit
mcp: [linear]                # names | inherit | none
skills: [quick-review]       # not used in MVP (open-questions default: skill scoping)
# body: system-prompt addendum
```

Each field resolves in this order: dispatch call → profile → director's defaults → global Demi config (the subagent extension's precedence).

**MCP scoping.**
- **Catalog:** `~/.pi/agent/mcp.json` plus `<cwd>/.mcp.json`; the project wins. Read only.
- **Selection:** a list of names, `inherit` (the director's *currently enabled* set, snapshotted at dispatch) or `none`. **Default `inherit`** (owner, default J): a dispatch's explicit selection wins, then the profile's list, otherwise the parent's currently enabled set.

| Harness | Delivery |
|---|---|
| Pi + owner's `mcp` extension | **Owner (Q12):** the extension gains a generic CLI flag (via `pi.registerFlag`), e.g. `--mcp <name,…>`, enabling exactly the named servers (servers are off by default). Nothing Demi-specific. Demi passes the resolved names; `inherit` is the director's currently enabled names. The existing `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT` handoff stays the extension's own subagent path, not Demi's. |
| Pi native `pi mcp` | Not used; per-process scoping is unknown. |
| Claude | Write `agents/<id>/mcp.json` with only the selected servers plus `demi`, then pass `--mcp-config <file> --strict-mcp-config`. Verified (S4): strict mode drops project `.mcp.json`, claude.ai connector and plugin-provided servers; `--setting-sources` alone never drops connectors. Plugins (including skills/LSP), the owner's user hooks and CLAUDE.md still load; the owner intentionally accepts this inheritance (Q31). For a Claude director, `inherit` means its `mcp_status` set. |
| ACP | `session/new.mcpServers` |

MCP OAuth is per harness: a server authorized in Pi isn't authorized in Claude. A first use opens a browser on the daemon host. Demi shows "needs auth" rather than hiding it.

**Skills and commands.** Harnesses discover skills themselves (Pi `get_commands`, Claude `system/init`), and Demi offers them as `/` completions. TUI-only built-ins (Pi `/settings`, `/tree`; Claude's terminal-only commands) don't exist headless. Attach to use them.

**Permissions.** Demi adds no sandbox.
- Pi has no gate beyond its extensions.
- Claude: Demi always launches with `--permission-mode auto` (owner, Q17) plus `--permission-prompt-tool stdio`; any `can_use_tool` that auto mode still raises is routed like other requests (§11 inbox routing). Profiles carry no permission key.

**Extensions in headless workers.** Owner (Q12): leave pane-control and the other extensions alone; no self-disable code in them, and `/vibe` needs no guard (it may never merge).
- With the owner's defaults, headless noise is limited to empty `setStatus` for `mcp` and `prompt-stash` and one stderr warning from `rpiv-ask-user-question`, with no crashes or hangs (S3).
- Memory only: `--no-extensions` plus an explicit `--extension` list cuts idle RSS from 165 MiB to 106 MiB (S3); it needs the extension paths and is an optional later tuning, not a correctness need.

## 11. Dispatch

This ports `/vibe` semantics out of the Pi process into the daemon.

| Role | Description |
|---|---|
| Director | **One global director** (owner, default D): the agent you always talk to; `demi` opens it. An ordinary agent with Demi's dispatch tools and a short director prompt section; Pi is the default harness. When its context gets full you start a fresh director session; the role and all agents carry over. |
| Worker | Any agent started by the director, another agent or the human. Every agent has the dispatch tools and may spawn its own subagents up to `max_depth` 2 below the director; their results and requests go to that parent. |
| Human | Can do everything a director can, from the TUI or CLI. |

Nested in-harness subagents (Pi's synchronous `subagent`, Claude's `Task`) are **not** Demi agents. They appear as `delegate` tool items with nested children, which the UI counts and shows; you can't attach to them.

**Tools.** The same set is served over both paths, with names mirroring vibe mode:

| Tool | Args | Returns |
|---|---|---|
| `dispatch` | `task, profile?, cwd?, workspace? (isolated/shared/join:<ws>), harness?, model?, thinking?, mcp?, name?` | `{agent_id, workspace}` immediately |
| `send` | `agent_id, message, mode? (steer when busy / follow_up / new)` | disposition |
| `wait` | `agent_ids?, timeout_ms? (≤120 s)` | settled results, or nothing yet |
| `agents` | `filter?` | terse rows: status, usage, context %, workspace, diffstat, last activity, open requests |
| `result` | `agent_id, full?` | last final text (capped) plus a transcript ref |
| `stop` | `agent_id, mode (park/kill)` | — |
| `inbox` | `agent_ids?` | open interaction requests of the director's subtree |
| `answer` | `request_id, response` | disposition |

The paths are:
- `demi-bridge`, a Pi extension with native tools and compact rows, preferred for Pi directors;
- `demi mcp`, a stdio MCP server for Claude directors (or Pi via MCP).

**Interaction routing (owner, Q10, default D).** The director is the owner's envoy to every agent. A worker's question or permission request is pushed to its **parent** (the director for direct workers) like a result; a parent that can't answer escalates it up the chain toward the director (`<agent-request id=… agent="w3">…</agent-request>`) and simultaneously opens in the owner's inbox. The director answers when it knows the answer and otherwise escalates: it summarizes, batches and asks the owner in conversation (owner, Q35). This is left to the model, guided by the director prompt; there is no hard gate. The owner can always answer directly in the inbox. Requests never expire; whichever answer arrives first wins, later ones get `already answered`.

**Rate limits (owner, Q9).** A rate-limited agent stops: lifecycle `Stopped{RateLimited}` (the harness process is parked to free memory), with the reset time if the harness reports it. Resume works as for `interrupted`. It is not queued and Demi never switches harness. The director gets a settled result with that status and decides with the owner how to resume: wait and Resume, or dispatch a new agent (any harness) handed the stopped agent's session ref/transcript path. Cost is always shown (tree, `agents` rows, stats).

**Results are pushed.** When a worker's turn settles, the daemon:
1. stores the final text and usage;
2. if a director exists and has a pending `wait` on this worker, returns it through the `wait`;
3. otherwise delivers `<agent-result id="w3" status="done" turn="t2">…</agent-result>` to the director. The text is truncated to 16 KiB; the full text is available through `result`. A busy director gets it as follow-up (Pi `follow_up`, Claude `priority:"later"`); an idle one starts a turn.
4. notifies the human if no director is listening.

While the human is attached to a director, the daemon doesn't hold its stdio. The bridge inside the interactive Pi then delivers results in-process (`pi.sendMessage(…, {triggerTurn})`) from the socket. Without a bridge (for example a Claude director), results queue in the registry until the lease returns.

**Limits.**
- `max_depth`;
- `max_running`, both global and per provider account (a Claude subscription window is shared by every session);
- `max_per_repo` writers.

At a limit, `dispatch` queues the agent (lifecycle `queued`) unless `no_queue` is set. Defaults: 8 global, 4 per Claude account and 3 writers per repo (owner machines have ≥ 24 GB RAM, so no halving). Idle workers park (§4).

**Director context hygiene.**
- Results are capped and rows are terse.
- A director never receives a worker transcript unless it asks with `result full`.
- The director prompt says: parallelize independent work, prefer `shared` read-only scouts, answer worker requests it can answer and escalate the rest to the owner concisely, and never merge into trunk.

## 12. TUI

**Scope (owner):** the TUI watches and lightly steers. It shows transcripts with tool rendering, the inbox and stats. Most steering goes through a director. Full interaction with one agent means inline-suspend attach (kitty tab as the alternate). There's no PTY preview.

The TUI is built on ratatui and crossterm, with the kitty keyboard protocol enabled. Transcript cards come from `demi-render`. All bindings live in one TOML keymap (open-questions default: keymap), and the theme is Demi's own file (open-questions default: theme).

**Layout**
- **Left:** the agent tree. Directors are shown with their workers nested; parked and exited agents are collapsible. The inbox count sits at the bottom.
- **Right:** the focused agent's transcript. Its header shows harness · model · thinking · workspace · diffstat · context bar.
- **Bottom:** the input box, which is `demi-editor` on `helix-core`. **The behavioural spec is Helix itself** (owner: the Pi `helix-mode` extension was best-effort). Where they differ, Helix wins, including motions that select as they move, `r` keeping the cursor, `w` stopping at punctuation and newlines, `v y` on one char, `N` after `*`, and `s` selecting all matches. S6's Pi-quirk cases get rewritten to Helix expectations. `handle_key` returns an `Outcome`: `Ignored` keys fall through to the TOML keymap (editor bindings win), `Submit(Default|FollowUp)` sends, `Escape` goes to the host chain, `ExternalEditor` uses the attach suspend path, and `Yank(s)` is copied by the host (OSC 52 or arboard). The mode indicator and border colour show the send mode. The inbox `editor` request reuses the same widget.
- **Overlays:** inbox, workspace diff summary, spawn form, command palette (the agent's `/` commands), help.
- **Narrow terminals:** the tree collapses into a one-line agent switcher.

**Keys (Normal)**

| Key | Action |
|---|---|
| `j`/`k` | next/previous agent (tree focus); `J`/`K` next/previous agent needing input |
| `tab` | cycle focus: tree → transcript → input |
| `,` / `.` | previous/next tool row (transcript); `enter` expand; `t` toggle thinking |
| `i` | Insert in the input box; `enter` sends (`auto`), `alt+enter` sends as follow-up |
| `space` | leader: `d` dispatch, `a` attach inline, `A` attach in kitty tab, `t` terminal in workspace, `e` `$EDITOR` in workspace, `r` inbox, `w` workspace (diff/forget), `c` compact, `m` model, `s` park, `x` kill, `p` profiles |
| `ctrl+c` | interrupt; press twice to also cancel queued messages |
| `g` | `gd` director, `gp` parent, `gi` inbox, `gw` jump labels |
| `ctrl+g` | edit the input in `$EDITOR` |
| `q` | quit the UI; agents keep running |

**Attach gestures.**
- `space a` suspends the TUI (leaves the alt screen, disables raw mode and keyboard flags), runs `zmx attach …` in the foreground, then re-initializes and redraws.
- `space A` runs `kitty @ launch --type=tab --cwd <ws> zmx attach demi-<id> …`, which needs `allow_remote_control`.
- `space t` and `space e` open a shell or editor in the workspace without touching the lease.

**Inbox.** One list across all agents, oldest first. Each request is rendered as a form by kind:
- select → a list;
- multiselect → checkboxes;
- questionnaire → tabbed questions with option previews;
- permission → allow / allow always / deny, plus a note;
- editor → the helix editor;
- form → generated from the JSON schema (simple types only).

Answering calls `requests.respond`.

**Notifications** fire when a request opens, when a worker settles with no listening director, and on an error or rate limit. Channels:
- the terminal bell;
- a desktop notification via the `notify-rust` crate (one API for both OSes);
- a kitty tab title badge `demi (2)`.

They are debounced per agent, and suppressed for the agent focused in a visible TUI.

**Rendering.**
- `demi-render` accepts normalized `demi-protocol` transcript items only; no harness wire types, session/provider I/O, or terminal backend belong in the library. The TUI owns crossterm; the standalone spike demo uses it, but `demi-render` has neither crossterm nor tokio.
- **Density first (owner):** about 90% of tool calls collapse to one physical row, `name <state> <params…> → <summary>`. Mouse-clicking a tool row or pressing `enter` on the focused row expands it; edits show a syntax-highlighted unified diff, execute rows show wrapped terminal output, and other tool kinds expose details. Full harness detail remains available by attaching.
- Layout and interaction share one row map: after wrapping, scrolling and clipping, map viewport `(column,row)` to the tool `ItemId`; expanded body rows are clickable, separators are not. Mouse and Enter toggle the same item. Return already-wrapped lines (one `Line` per screen row; do not ratatui-wrap them again). Cache item rendering by `(id, content revision, width, view, theme)` and invalidate on any key change. Rebuild the map/cache on reflow or resize; the host validates coordinates against the viewport.
- Assistant markdown uses the pinned crate stack; highlight top-level fenced code, thinking is collapsible, and compaction appears as markers. The current choice, quality caveats and engine trade-off are in [REFERENCE › S5b](REFERENCE.md#s5b-pinned-render-crates).
- **Streaming is not tail-only.** The S5b prototype re-renders the full document on each update and reports a conservative stable prefix before a top-level blank-line boundary; possible forward-link references (`[`) are held back because later definitions can change earlier spans. No tail-only cache is implemented. In tested fixtures/regressions, frozen rows did not change and final text/styles equalled one-shot output for the tested widths and both highlighting engines; cross-fence footnote numbering remains a limitation, not a universal equality guarantee. Resize recreates the stream. Incremental/context APIs and performance budgets are M1 work.
- Demi wraps tool output itself (markdown renderers typically leave code blocks unwrapped). Mermaid uses pinned `merman` (owner preference); on parse, unsupported-family or width overflow, show a notice plus the source. Use `OverflowPolicy::Error`, not `Fallback` (which produced a ~200-line key/value dump).
- S1 remains the visual reference; S5 is the historical extraction baseline, not the product dependency recommendation. Image previews are later scope, not part of the M1 markdown/diff stack.

**Performance.**
- S5b measured first-use grammar compilation in the prototype (not end-to-end first paint); no measured `<50 ms` first-paint guarantee exists. Build, binary-size and engine figures are in [REFERENCE › Crates and libraries](REFERENCE.md#crates-and-libraries).
- Only the focused transcript should render; cache settled item lines under the key above. Other agents update only their tree row, throttled to 4 Hz. M1 must set end-to-end budgets.

## 13. Roadmap and risks

The milestones below are the implementation plan. M1 is under way ([M1.md](M1.md)); nothing beyond its completed tickets exists. Each milestone should end in something the owner can dogfood.

**M0: spikes** (throwaway code in `spikes/`). Findings are recorded; S5b validation status is in STATUS.md. Details in [REFERENCE › Spike findings](REFERENCE.md#spike-findings).

| Spike | Question | Outcome |
|---|---|---|
| S1 render | Can Pi's components render replayed Pi and Claude transcripts? | Yes; rejected for Pi coupling, kept as the visual reference ([result](../spikes/s1-render/RESULT.md)) |
| S2 shim | Does a Node shim survive daemon `kill -9`, replay from seq, LF framing, 2 MiB records? | Yes; requirements folded into §4 ([result](../spikes/s2-shim/RESULT.md)) |
| S2b/S2c native shim | Rust `demi shim` against S2's oracle; systemd units; macOS portability | 43/43 checks, 1.5 MB RSS, no `cfg(target_os)`, Apple targets type-check. S2c: unit teardown kills agents; owner accepts the risk and chose no Linux-only wrapper ([result](../spikes/s2b-shim/RESULT.md)) |
| S3 Pi live | Session paths, send modes, abort, dialogs, zmx handoff, cache warming, RSS | Handoff continuity verified; zmx contract pinned; dialog cancel only via `cancelled:true`; no idle cache warming by default; 165 MiB idle ([result](../spikes/s3-pi-live/RESULT.md)) |
| S4 Claude live | Steering, interrupt, permissions, AskUserQuestion, usage, strict MCP, handoff, two writers | Nearly all headless claims verified; new: autonomous turns, trust prompt on attach, forks on two writers, `CLAUDE*` env strip; 255 MiB idle ([result](../spikes/s4-claude-live/RESULT.md)) |
| S5 render-rs | Historical Codex extraction/visual baseline: markdown, wrap, highlight, diff, streaming, Mermaid | Original experiment extracted about 12.9k lines; retained only as the historical visual/extraction baseline. Owner rejected vendoring; do not use it as the product dependency recommendation ([result](../spikes/s5-render/RESULT.md)). |
| S5b pinned render crates | Replace the vendor recommendation; test pinned markdown/diff/highlight/Mermaid stack and dense tool interaction | Prototype and regressions recorded; current choices, limits and measurements in [S5b result](../spikes/s5b-render-pinned/RESULT.md) and [survey](../spikes/s5b-render-pinned/SURVEY.md). `tui-markdown` is experimental; no first-paint guarantee. |
| S6 editor-rs | A `helix-core` input widget based on the owner's Pi `helix-mode` tests | 58 pass (17 ported owner cases, 33 README behaviours, 8 Helix extras); 5 conflicting Pi-spec cases ignored. This does not prove Pi semantics match Helix. Owner chose Helix as authority; record/rewrite the divergences in M1 ([result](../spikes/s6-editor/RESULT.md)). |

**M1: Pi core, human-driven.** In progress; tickets and status in [M1.md](M1.md). The owner reviewed the design through Round 4 and the Defaults (2026-10-24).
- Components: shim, demid (registry, router, park/resume, restart reconcile), the Pi adapter (codec, driver, fixtures), jj create/diff/forget, the CLI (`dispatch`, `ls`, `send`, `stop`, `attach`), TUI v1 (tree, live transcript, Helix input, inbox for Pi dialogs, stats), the inline attach lease and the bridge's session-trace hook.
- *Exit:* the owner runs three Pi workers in three jj workspaces, closes the terminal, reopens it, answers a question, attaches to one worker, and merges one by hand. A guided real-Mac run remains required **last, before M1 exit**; Mac and CI are not yet verified or implemented.

**M2: Directors.**
- Components: `demi-bridge` (dispatch/send/wait/agents/result/stop, MCP inheritance), result push, profiles, MCP scoping, limits and queueing, notifications, idle parking.
- *Exit:* a `/vibe`-style workflow runs entirely through Demi, and `/vibe` can be retired.

**M3: Review.** Conflict surfacing, stale handling, the git fallback, hunk integration, kitty shortcuts, terminal and editor in the workspace.

**M4: Claude Code.** The Claude adapter (codec, driver, fixtures), the permission and questionnaire inbox, `demi mcp` for Claude directors, the rate-limit meter, mixed-harness dispatch.

**Later.** The ACP adapter, adopting external sessions, remote hosts over SSH, transcript search, budgets, images and mermaid polish.

| Risk | Signal | Fallback |
|---|---|---|
| `tui-markdown` (experimental) falls short | dogfooding vs S5b snapshots | **replace** it with our own pulldown-cmark renderer (about 1.9k lines, S5 estimate); never two implementations, never vendor |
| `helix-core` git dependency (internal, unversioned API; no release in over a year) | build breaks on a tag bump | stay pinned to the tag; if it ever breaks irrecoverably, reimplement the needed motions (S6 Option B, ~1k lines) rather than vendoring |
| Harness protocol drift | fixture tests fail on a version bump | `#[serde(other)]` / untagged fallbacks; `raw` events |
| Memory: idle Pi about 165 MiB, Claude about 255 MiB | `daemon.status` RSS | aggressive parking; cap `max_running`; `--no-extensions` allowlist for Pi workers (106 MiB) |
| A systemd unit stop kills agents (S2c) | agents go `interrupted` when a terminal closes from a `.service` or stopped `.scope` | Owner accepts the risk (Q23); no Linux-only wrapper. Document the limitation; retain sleep/wake and in-flight behavior as unverified. |
| Claude headless differs from its docs | S4 mostly verified; unexercised items in §14 gap 17 | degrade capabilities (e.g. no questionnaires → plain permission) |
| Handoff feels clunky | dogfooding | a PTY preview (tui-term + vt100), or keep the agent attached until it exits |
| jj churn with many writers | dogfooding | `shared` for read-only work; owner merges |
| Shared Claude rate limits | `rate_limit_event` | agents stop as `rate_limited` (Q9); per-account `max_running`; owner/director choose a manual handoff |

## 14. Gaps and required research

Closed rows keep their number; the decision lives in the section named.

| # | Gap | Why it matters | Proposed research or spike | Blocks |
|---|---|---|---|---|
| 1 | ~~Registry schema~~ | — | **Decided: §5 Registry.** | — |
| 2 | ~~Pi session ref for a fresh agent~~ | — | **Closed (S3): §4 Spawn, §6 Launch.** Demi picks the path; the file appears at the first prompt. | — |
| 3 | **Session ref drift while attached.** Pi: answered (§8 drift rules), but `/resume`, `/fork` and `/tree` weren't exercised live. Claude: `/resume` or fork changes the session id; no detection yet. | Silent continuation of the wrong branch or session. | Pi: fixture-test the trace rule in M1 with the fake harness plus one live `/resume`/`/fork` check. Claude: a `SessionStart` hook, or `claude agents --json` by pid at exit; verify in M4. | M1 (Pi), M4 |
| 4 | ~~zmx contract~~ | — | **Closed (S3): §8 zmx contract.** Residuals in gap 25. | — |
| 5 | ~~Log retention vs hydration~~ | — | **Decided: §5 Log retention.** | — |
| 6 | ~~Snapshot-then-subscribe race~~ | — | **Decided: §5 Snapshot then subscribe.** | — |
| 7 | ~~Daemon discovery, start race, version skew~~ | — | **Decided: §5 Start race and version skew.** | — |
| 8 | Process survival across systemd unit teardown. S2c: stopping a `.scope` or exiting a terminal run as a `.service` kills setsid'd agents; launcher death alone does not. Sleep/wake and in-flight requests remain untested. | Agents can become `interrupted` on some Linux desktop setups. | **Decision closed (Q23):** owner accepts the risk; no Linux-only wrapper. Keep the limitation visible and test sleep/wake behavior during M1. | M1 |
| 9 | ~~Config and paths~~ | — | **Decided: §5 Config; `etcetera` XDG strategy.** | — |
| 10 | ~~Pi RPC behaviours unverified~~ | — | **Closed (S3): §6 Send, Interrupt, Stats, Questions.** | — |
| 11 | Testing strategy | — | **Proposed, not implemented:** fake harness driven by JSONL; codec fixture tests; PTY smoke test; temporary `HOME`/`XDG_*` and disposable jj repos. GitHub Actions Ubuntu + macOS lanes are a plan only; no product CI/workspace exists. Port S2b's `test.mjs` rather than retaining Node in Rust tests. | M1 |
| 12 | ~~`wait` vs push delivery~~ | — | **Decided: §5 Result delivery.** | — |
| 13 | **Bridge delivery while attached:** how the bridge in an interactive Pi claims queued results, and how demid knows a bridge is live (vs queueing). Bridge installation into Pi and version skew with demid are unspecified (now also needed in M1 for the session-trace hook). | Results can be lost or duplicated, or the director is never woken; drift goes undetected. | A bridge `hello{client:"bridge", agent_id}` followed by `results.claim`. Install as a local Pi package from `bridge/` and check `protocol_version`. | M1 (install), M2 |
| 14 | **MCP flag for the owner's `mcp` extension:** approved in principle (Q12): a generic `--mcp <names>` flag. Exact flag name/semantics (unknown names, interaction with saved enable state) to settle in the PR. | Pi MCP scoping depends on it. | Small PR to `pi-extensions` at M2. | M2 |
| 15 | ~~Extension exclusion~~ | — | **Owner (Q12): leave extensions alone.** S3 saw no crashes with defaults. The `--no-extensions` allowlist is optional memory tuning only. | — |
| 16 | ~~Notifications without a desktop session~~ | — | **Decided: §5 Notifications.** | — |
| 17 | **Claude headless residuals** (most claims verified in S4): `elicitation`, `request_user_dialog`, multi-select AskUserQuestion, auto-compaction, `rate_limit_event` warning/rejected states, `--fork-session`, `stop_task`, hooks registered via `initialize`, leaf choice on resume (`last-prompt.leafUuid` vs file order), whether `now` hard-aborts tools that can't be backgrounded, `get_usage` field stability. | Adapter capabilities and hydration edge cases. | Record fixtures for each during M4 (live calls need authorization). | M4 |
| 18 | **Attach for harnesses without a TUI** (ACP agents; `attach: false`): the UI behaviour is unspecified. | ACP adapter UX. | Hide `space a`/`A`; offer only the workspace terminal and editor. Decide when ACP lands. | Later |
| 19 | ~~Pi idle cache-warming spend~~ | — | **Closed (S3): not applicable by default.** Idle warming needs `cacheWarming:"idle"` and an Anthropic model; parking is for memory only. | — |
| 20 | **Claude autonomous turns:** background Bash and Agent completions start turns Demi didn't send (`result.user_message_uuids: null`). | Status, result delivery, inbox and the lease must not assume every turn has a Demi send; attach `wait` may never see idle while background tasks run. | Codec and driver handle them as ordinary turns (§6, §7); fixture-test with `stream-now-backgrounds-bash`; define attach `wait` vs running background tasks (`background_tasks_changed`). | M4 |
| 21 | ~~Claude trust prompt on first attach~~ | — | **Owner (Q30, Q34):** headless skips trust natively; on attach Demi prompts once and writes the workspaces-root trust entry on yes (§8). No setup command. Concurrent-write hazard to verify in M4. | M4 |
| 22 | ~~Claude config inheritance~~ | — | **Accepted by owner (Q31):** plugins, user hooks and CLAUDE.md intentionally load in workers, including under strict MCP. | — |
| 23 | **macOS on real hardware:** no Mac run yet. Unverified: launchd reparenting on Kitty.app quit, notify-rust's ObjC half and bundle id, zmx on macOS, kitty remote control, and whether `periodic` tmp cleaning touches live sockets. | macOS is first-class. | Guided real-Mac check **last, before M1 exit** (Q28); remind the owner. Linux-only evidence and planned CI do not establish macOS behavior. | M1 exit |
| 24 | **C build dependencies.** Highlighting is pure-Rust `fancy` (Q32), but `helix-core` still brings `tree-house`'s C runtime (no grammars, no feature to remove it), so a C compiler is still needed (Xcode CLT on macOS). Fancy costs ~30–290 ms on a grammar's first use and two-face excludes some grammars. | Toolchain friction; first-highlight latency. | Pre-warm common grammars off the UI thread; list excluded grammars in M1. | M1 |
| 25 | **zmx residuals:** kitty graphics after reattach; terminal closed while a client is attached; the `sh -c` exit-code wrapper. | Attach polish; exit codes. | Check during M1 attach work. | M1 |
| 26 | ~~Vendored Codex upkeep~~ | — | **Moot:** no vendoring (owner). See S5b for pinned crates. | — |
| 27 | **Pi orphan tool call:** closing stdin with a dialog pending leaves a `toolUse` with no result in the session. Pi reopens it; how the next turn treats it is untested. | Resume after a crash or kill mid-dialog. | Park cancels dialogs first, so only crashes hit it; add a resume fixture in M1. | M1 |
