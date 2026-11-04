# Demi design

The single implementation design. External facts and evidence: [REFERENCE.md](REFERENCE.md). Owner decisions: [OPEN-QUESTIONS.md](OPEN-QUESTIONS.md), cited here by number or letter. Progress: [STATUS.md](../STATUS.md).

1 Decision · 2 Product · 3 Architecture · 4 Process model · 5 Daemon API · 6 Adapters · 7 Normalized vocabulary · 8 Attach · 9 Workspaces · 10 Profiles and capabilities · 11 Dispatch · 12 TUI · 13 Roadmap and risks · 14 Gaps

## 1. Decision (ADR-0006)

**Status:** proposed 2026-10-22; direction confirmed by the owner 2026-10-23. Owner decisions (chat rounds and the Defaults review) are cited by number or letter and logged in OPEN-QUESTIONS; other detail is the implementer's design. The text describes M1 as built; anything later is marked with its milestone (M2–M5) or as planned. Supersedes ADR-0001 to ADR-0005 (last in jj change `wzoqpvnp`, commit `9131f834`). The M0 spikes and the M1 design-audit reports are in jj change `rsxmxkny` (commit `6e03f31d`).

**Context.** The previous Demi grew to about 85k lines of Rust in 11 days building its own agent loop, providers, ledger, context store, extension host, tools and TUI, none of which is the product. The owner wants to dispatch work from a central agent to many agents in any repo, each in its own jj workspace; keep them running in the background; watch, steer and answer them from one terminal; and jump into any one of them. Pi RPC and Claude Code headless stream-json already expose the control this needs and resume their sessions in their own TUIs; the owner's `/vibe` mode proves the director/worker model on Pi RPC.

**Decision.**
1. Demi never runs an agent loop, calls a model provider, implements tools, or manages context or compaction. The harnesses do: Pi first, Claude Code second, ACP agents later.
2. Demi is a per-user daemon `demid` that supervises harness children through per-agent shims (agents survive daemon and UI restarts), a registry, adapters that normalize each harness into one ACP-shaped vocabulary, jj-first workspaces with a git fallback, dispatch tools for director agents (the Pi extension `demi-bridge` and the MCP server `demi mcp`), and a TUI.
3. Attach is a single-writer lease handoff to the harness's own TUI under zmx; there is no live co-attach (§8).
4. Harness session files are the source of truth. Demi never replays work; an interrupted turn resumes only when someone asks (§4).
5. **Stack:** one Rust multicall binary (tokio, ratatui, rusqlite, nix) plus a thin TypeScript `demi-bridge`, TS because Pi extensions must be, with types generated from the Rust protocol's JSON Schema. **No vendored code** (owner): `demi-render` uses the exact-pinned crates chosen in S5b ([REFERENCE › Crates and libraries](REFERENCE.md#crates-and-libraries)); highlighting is pure-Rust `fancy` (Q32); `tui-markdown` is the only markdown renderer (Q33), to be replaced by an own pulldown-cmark renderer only if it proves inadequate, never run alongside it. The input editor is built on `helix-core`.
6. **Linux and macOS, equally first-class**; no Windows. No hand-written OS-specific code paths: cross-Unix crates (`nix`, `notify-rust`, `arboard`) and one path convention (§4). An OS branch that seems unavoidable goes to the owner (§14), never in silently.
7. No sandbox. Agents run with the owner's OS authority; workspaces are for merge hygiene, not security.

**Why Rust.** One binary, so remote and Claude-only hosts need no Node; a native shim at 1.5 MB RSS against 51 MB for Node (S2b); instant start; official ACP and MCP crates; Helix's real editing engine; a compiler-checked long-lived daemon. The hand-written Pi and Claude serde types are ours to maintain.

**Rejected alternatives.**
- Keep building the Rust harness: rebuilds what Pi and Claude Code already do.
- Adopt an orchestrator (Claude Squad, agent-of-empires, Paseo, Conductor, cmux): tmux- or desktop-centric, screen-scraped status, no jj, MCP scoping or structured stats.
- Host real TUIs in tmux/zmx and screen-scrape: loses structured events, stats, interaction routing and steering; the owner dislikes tmux.
- ACP as the only adapter: no mid-turn steering, lowest-common-denominator stats and compaction, a weak Pi adapter. ACP stays the vocabulary's shape and a later adapter.
- Grow `/vibe` inside Pi: workers die with the director, no cross-project view or other harnesses, widget-only UI. Its semantics are ported instead (§11).
- All-TS on pi-tui (S1 proved it works): Pi's schema would become every harness's rendering schema, with Pi's UI churn and a Node process per shim.
- Rust daemon with a TS TUI: splits the busiest seam (events → rendering) across two toolchains.
- Claude Code `--bg` as the backend: can't be combined with stream-json; used only to discover sessions.

**Consequences.** Prompt caching, compaction, providers, auth and tools are maintained upstream, and harness skills, extensions and MCP keep working inside agents. In exchange Demi is coupled to changing wire protocols (mitigated by tolerant decoding, recorded fixtures and snapshot tests), has no live co-attach, and pays a harness process per running agent: idle RSS about 165 MiB for Pi with the owner's extensions (106 MiB with `--no-extensions`) and about 255 MiB for Claude (S3, S4), mitigated by parking. **Policy (Q2):** personal use only; Demi must never be distributed as a way to route other people's subscription credentials.

## 2. Product

**One terminal to direct many coding agents.** You talk to a director agent. It dispatches workers into any directory, each in its own jj workspace, and they keep running after you close the terminal. Demi shows each agent's live progress, context and cost, gathers their questions into one inbox, lets you steer any agent without stopping it, and hands you the real Pi or Claude Code TUI when you want to drive one yourself.

**Workflows**
1. **Direct.** `demi` opens a director (a Pi session with Demi's dispatch tools). It dispatches `w1 scout` (shared, read-only), then `w2 implement` and `w3 tests` (isolated). Results come back to the director by themselves.
2. **Watch.** The agent tree shows each agent's status (thinking, tool, waiting on you, idle, parked), context %, cache-hit %, cost, nested subagents and diffstat. Selecting an agent streams its transcript, rendered the same way for every harness.
3. **Answer.** Questions and permission prompts go to the worker's director first (your envoy) and also into your inbox. You answer there or tell the director to answer for you.
4. **Steer.** Type into any agent: a busy agent gets the message at its next step (steer) or after the turn (follow-up). `ctrl+c` interrupts. Compact or change model/thinking without attaching.
5. **Jump in.** `space a` waits for the agent to settle (or interrupts it) and runs `pi --session …` or `claude --resume …` inside zmx. Quit or detach to return; the agent goes back under headless control.
6. **Review.** Open the workspace diff or dispatch a fix. Merging into trunk is always yours (Q14). Then forget the workspace.
7. **Leave.** Agents keep working under the daemon; idle ones are parked to save memory (M2).

M1 is the human-driven subset: the owner dispatches with `demi dispatch`, answers in the inbox, parks explicitly, and reviews and merges by hand. Directors and auto-parking arrive in M2 (§13), as do slash commands in the Demi input, including compact and model/thinking changes (M2-15).

| Area | MVP (M1) | Next (M2–M4) | Later |
|---|---|---|---|
| Harnesses | Pi RPC | Claude Code stream-json (M4) | ACP (Codex, OpenCode, Cursor, Gemini) |
| Persistence | daemon + shims; survives UI and daemon restarts; park/resume | idle auto-park | — (no adopting sessions Demi didn't start, Q19) |
| Dispatch | `demi dispatch` CLI, human-driven | directors via `demi-bridge` / `demi mcp`; result push; `wait`; limits and queues | budgets |
| Workspaces | jj create, diff, forget; shared mode; settled diffstat; frozen-parent nested dispatch | git-only repos (Q15) and stale handling (M3) | per-repo build-cache policy |
| Visibility | tree, live transcript, context/cache/cost | subagent counts, widgets, status lines, rate-limit meter | transcript search |
| Interaction | inbox: select/confirm/input/editor | director-first routing and inbox tools (Q10); Claude permissions and questionnaires; notifications | |
| Control | send (steer/follow-up), interrupt, park, kill, resume, Resume all | compact, model/thinking, slash commands | — |
| Attach | inline handoff via zmx | kitty tab; terminal/editor in workspace (M3) | — |
| Capabilities | — | profiles and MCP scoping (M2) | skill scoping |
| Editing | helix-mode input | helix navigation in tree/transcript | — |
| Hosts | local | remote hosts over SSH (M5, Q18) | — |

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

**Non-goals:** an agent loop, tools, providers, context management or caching; sandboxing or security policy; live co-attach or rendering arbitrary TUIs inside Demi; Windows; tmux; a product for other people's subscriptions.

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
| `demi-protocol` | pinned ACP schema types re-exported as `acp`; Demi daemon API types, `SpawnSpec`, the transcript reducer; serde + schemars | no Demi crate |
| `demi-shim` | child supervision, seq log, control socket, flock | nix, tokio (`current_thread`), serde_json; no Demi crate |
| `demi-adapters` | `pi/` (built), `claude/` (M4), `acp/` (later): pure `codec`, `driver`, the tool classification table | protocol |
| `demi-fake` | test-only scripted harness `demi-fake-pi` speaking Pi RPC from JSONL (Claude in M4) | no Demi crate (dev: adapters, protocol) |
| `demi-it` | test-only `demi-it` multicall binary (`shim`, `fake-pi`, `daemon`) and the daemon, CLI, attach and PTY end-to-end tests | demi, fake |
| `demi-daemon` | registry, router, attach lease, workspaces, history/retention, capacity/FIFO, results, request routing, idle parking and notification policy | protocol, adapters, shim (only `private_dir`) |
| `demi-render` | items → ratatui lines: pinned markdown/highlight/diff crates plus dense tool rows, expand/collapse hit-testing, diff view, `StreamingMarkdown`, Mermaid with source fallback (§12) | protocol; never tokio or crossterm |
| `demi-editor` | Helix-behaviour input widget on `helix-core` (git tag `25.07.1`; not on crates.io) for buffer, selection, transactions, undo and motions; own keymap, modes, labels, soft wrap and widget. Helix types never leave its API | — |
| `demi-tui` | app: tree, transcript, inbox, overlays, attach gestures | protocol, render, editor |
| `demi` | multicall binary: TUI, CLI, `daemon`, `shim`, `attach-exec`; `mcp` (rmcp) arrives with directors | daemon, protocol, shim, tui |
| `bridge/` (TS, M2) | Thin Pi extension: a lifecycle-scoped JSON-RPC client (`node:net`), generated protocol types (M2-03), native dispatch/send/agents/stop/wait/result tools (M2-04/05), and subtree-scoped `inbox`/`answer` plus routed-question pushes (M2-07). Its sources are embedded and installed by `demi-adapters`; it adds no agent loop or provider client | Pi extension API |
| `fixtures/` | recorded sessions `fixtures/<harness>/<scenario>.jsonl` (Pi from S3; Claude from S4, for M4) | — |

**Rules** (each is stated here once; sections reference it)
- Only `demi-adapters` knows harness wire formats. `demi-daemon` drives harnesses only through `demi_adapters::driver::{Harness, Driver}` (§6); it still picks Pi as its only harness and advertises the `attach.pi.zmx` capability. Render and TUI code see only `demi-protocol` types. No crate depends on a model-provider SDK.
- Decode tolerantly: unknown records become `raw` events and never crash anything. Every harness version bump reruns the codec fixtures. Untested versions are never refused, and there is no version warning (Round 7).
- Harness session files are the truth; Demi never edits them. The registry is rebuildable metadata.
- One writer per session: the attach lease plus one flock, `shim.lock`, held by the RPC shim or by the `demi attach-exec` helper (§8). No automatic replay or resume.
- Persist intent before external work (the agent row before the shim spawn, the workspace row before `jj workspace add`) and reconcile on daemon start. Logs are the truth; there is no ledger. The other durability code (replay from seq 1, tick records, replay gating, a persisted stop intent, prompt-receipt barriers, persisted lease states, logged-hydration replay) each fixed a real review finding. Add no new crash-window machinery without an observed failure (Round 6 I).
- Every jj command Demi runs sets `--config snapshot.auto-update-stale=false`. Never delete a directory Demi didn't create.

## 4. Process model

**`demid`** is the only stateful coordinator: it owns the registry, runs the adapters, routes commands and events, polls stats, and in M2 delivers director results and descendant interaction requests. It has no UI. Exactly one runs per user per host (`demid.lock` plus the socket, §5 Start race). The first `demi` client auto-spawns it, tmux-server style, with `setsid` (Default B). No service-manager units and no OS-specific survival tricks such as `loginctl enable-linger` (Q4): reboot or logout ending agents is accepted, and they come back `interrupted`.

**`demi shim`** runs one per running agent and is protocol-ignorant (the conmon pattern; proven by S2 and S2b, whose checks are now `demi-shim`'s tests).

| Concern | Requirement |
|---|---|
| Start | The shim forks once. The foreground parent blocks on an O_CLOEXEC readiness pipe and prints `ready <shim-pid> <child-pid> <sock>` (exit 0) or `error: …` (exit 1): a synchronous, fail-closed start without polling. |
| Detach | The child calls `setsid()`, points stdio at `/dev/null`, ignores SIGHUP and SIGPIPE, sets umask 077. No `posix_spawn`. |
| Exclusivity | Non-blocking `flock(agentDir/shim.lock)` for the shim's whole life: it prevents double spawns (`error: … agent already has a live shim`) and is the liveness probe. Stale sockets are unlinked only under the lock. |
| Child | Own process group (`process_group(0)`, so signals reach grandchildren such as Pi's bash tool), stdin/stdout piped, stderr to `stderr.<launch>.log`. `pre_exec` restores the umask and default SIGHUP. Every shim fd is CLOEXEC, so an orphaned harness never holds the lock or the pipe. |
| Draining | Always read stdout, even with no client (Pi stalls on backpressure); the log file is the buffer. LF-only `read_capped` holds at most 8 MiB + 1 byte of a line. Clients copy record-aligned byte ranges from the file, so catch-up and live follow share one path. One writer task does stdin, so evicting a client can't tear a line. |
| Log | One per launch, `events.<launch>.log`, records `<seq>\t<o\|i\|t\|x>\t<unix ms>\t<payload>`, seq from 1, LF-only. `o` is a stdout line; `i` a stdin line, logged just before it is written (a `write` reply returns its seq); `t` an empty time mark appended on a `tick` request, so time passes in the log without output; `x` an oversized stdout line as `<bytes>\t<first 1 KiB>` (§6). On restart, rebuild a sparse index (every 256th record) and truncate a torn tail; a failed append truncates its partial bytes. No fsync: a host crash loses the tail (a lost turn, not corrupt state). |
| Socket | `<runtime>/s/<agent-id>.sock`, 0600 in a 0700 owner-checked dir; one 103-byte limit on both OSes, longer paths fail closed. Peer uid via tokio `peer_cred()` (no cfg). |
| Protocol | LF-delimited JSON requests `read{from}`, `write{line}` (rejected if it contains LF), `signal{sig, group?}`, `status` (includes the shim version; the daemon never sends it), `tick`, `close_stdin`, `ack_exit`. Output is multiplexed: log records start with a digit, JSON replies and `{"event":"exit",…}` with `{`. Exit is sent only after the client caught up to the final seq. `signal{group:true}` stays valid after the child exits (pgid reuse once the whole group exits is an accepted residual); a single-pid signal is refused after exit. |
| Clients | One at a time; a new connection evicts the old, so a hung daemon can't wedge an agent. |
| Exit | After stdout drains, flush an unterminated last line, write `exit.<launch>.json` atomically, linger until `ack_exit` or 24 h (`--linger-secs`), then unlink the socket and exit. If grandchildren hold stdout 5 s after the child exits, finalize anyway. demid also sweeps exit files on startup. |

`<runtime>` is `/tmp/demi-$UID` on both OSes (0700, owner-checked; never `$TMPDIR`, which is too long on macOS).

**Detachment.** Daemon and shims are detached with `setsid` only. On Linux that doesn't leave the launching systemd unit, so stopping the terminal's `.scope`, or any exit of a terminal run as a `.service`, kills shims and children (they read `interrupted`); launcher death alone doesn't (S2c, [REFERENCE › Spike findings](REFERENCE.md#spike-findings)). The owner accepts this with no Linux-only wrapper (Q23). macOS launchd reparenting on terminal-app quit is unverified (gap 23). Upgrading demid means restarting it; shims keep agents alive. Upgrading the shim or a harness means parking and relaunching the agent.

**Filesystem**

```
<runtime>/demid.sock, <runtime>/s/<agent-id>.sock        0700 dir, 0600 sockets
<runtime>/zmx/                                          Demi's own ZMX_DIR (§8)
~/.local/state/demi/
  demi.db  demid.log                                    registry (SQLite, WAL); daemon log
  agents/<agent-id>/
    shim.lock  shim.sock  shim.log                      lifetime lock; an unused second socket; shim diagnostics
    events.<n>.log  stderr.<n>.log  exit.<n>.json       per launch n
    launch.<n>.json                                     argv, env keys (no secret values), cwd
    attach.<lease>.exit                                 per attach lease (§8)
    mcp.json                                            generated Claude MCP config (M4)
~/.local/share/demi/director/                           global director cwd; shared, no workspace (Q39)
~/.local/share/demi/pi-sessions/<agent-id>/             Pi --session-dir; never deleted (Default T)
~/.local/share/demi/bridge/<sha256>/                    embedded Pi extension sources (M2-03/05/06)
  index.ts  client.ts  protocol.ts  tools.ts
  delivery.ts  director-prompt.ts  requests.ts  environment.ts  files 0600; install dir 0700
~/.local/share/demi/workspaces/<repo-slug>/<ws-id>/     isolated workspaces
```

Paths come from `etcetera`'s XDG strategy on both OSes, never `~/Library` (Default X). The global director uses private Demi-owned `data/director/`, shared mode without a workspace. Demi records a `SessionRef` and passes it on every launch; Pi uses `pi-sessions/<id>/<id>.jsonl` chosen before spawn, while Claude files stay where Claude keeps them. The Pi adapter embeds all eight sources listed above, hashes their names/contents with SHA-256, and installs them atomically under `data/bridge/<sha256>/` (0700 directories, 0600 files). Every source is verified before argv construction; failures name the path/reason. Old content-addressed installs remain. The role-gated bridge adds director guidance in `before_agent_start` as a structured system-prompt section, preserving the owner/profile addendum composed by the adapter (§10). This is internal app data, not a Pi resource install: `~/.pi` and plain Pi are untouched.

**Lifecycles**
- **Spawn:** admission is serialized across dispatch, manual resume, send-to-relaunch and dormant attach (M2-10). Insert the agent and its FIFO intent together before external work. Over capacity it stays `queued`: no workspace preparation, launch row, agent directory or harness process. Admission reserves `starting` and discards the pending intent before handing it to the actor; then (1) prepare the workspace; (2) write `launch.<n>.json` and the launch row; (3) start the shim with `Harness::argv` (which also creates the Pi session dir) plus Demi's identity env (§5) and wait for `ready`; (4) send the task; (5) `running`. The planned handshake step (Pi `get_state`; Claude `initialize`, with capabilities from the first `system/init`) is not built: M1 sends the task straight after `ready`. Spawn is asynchronous: a workspace or launch failure leaves the agent `failed` (run status `idle`) after `demi dispatch` already printed success. `demi ls` shows STATUS `failed` with the reason under the table, `ls --json` has it in the row, the TUI tree shows `failed: <first line>` and its header `failed`, and `demid.log` has it. `send`/`resume` relaunch a failed agent if its workspace allows; attach refuses it (§8). The client that starts the daemon passes its environment and cwd to every later shim, as tmux does. A Pi session file appears only when the first prompt's user message completes, so park, hydrate and attach treat a missing file as an empty transcript.
- **Daemon restart:** for each live shim (lock held), reconnect and replay **the current launch's log from seq 1** through a fresh codec, emitting nothing up to the persisted `last_seq`, then go live. The codec is a reducer: open dialogs, tool calls, message ids and a held assistant error exist only in its state, and answers, cancels and interrupts exist only on the logged stdin side (Pi has no "dialog closed" event), so one ordered two-way log keeps one total order without a second store. Replay is at-least-once; consumers dedupe by cursor, and `last_seq` is persisted after processing. A dead shim makes the agent `exited` or `interrupted` (Exit classification). Interrupted turns never resume automatically. Persisted `queued` intents are explicit pending dispatch/resume/send requests: startup drains only those, in their original order, after reconciling live shims and leases. Once admitted, an intent is no longer pending; a restart during launch follows the ordinary failed/interrupted reconciliation, not a replay. Finished agents stay dormant metadata: no actor, transcript, ring or replay task; commands create an actor lazily, transcript reads don't, and finished event logs are never read on startup. A failed connect to a live shim marks the agent `failed`; `lost()` stops retrying after 5 s, leaving it `running`.
- **Exit classification.** An unrequested exit with code 0 is `exited`. A non-zero exit or a signal, at any status, is `Interrupted{reason}`: the code or signal, then up to 20 non-empty lines from the last 16 KiB of `stderr.<n>.log`; a shim that died without an exit record says so. A killed shim gives the child EOF, so it exits without an exit file and the agent is `interrupted`. `demi ls` prints each reason; the TUI row shows its first line. Thus a Pi startup error from a missing or throwing extension remains visible in the interrupted stderr tail; failure to install or verify the extension is reported before spawn as a failed agent reason.
- **Resume** (one agent, or **Resume all**: `demi resume --all`, TUI `space ctrl+r`). For `interrupted` agents, never automatic, never replaying a recorded command:
  1. Relaunch headless on the agent's `SessionRef` (Pi `--session <file>`, Claude `--resume <id>`). Resume all goes directors first, then by most recent activity, continues past a refusal and reports it (M2-10: respects global and per-repo capacity for workers, queueing excess workers; directors are exempt).
  2. If the agent was **mid-turn** (last status thinking/tool/compacting/retrying, or waiting on a request), send the resume message: *"Demi: your previous turn was interrupted ({reason}, {time}); this was not a rejection of your last action. Re-check the current state (files, workspace, running processes) before repeating any side effect, then continue the task."* `{reason}` is "its process ended: <first reason line>". Configurable from M2 (`resume.message`). A request that was open is marked `expired` (its dialog died with the process), so the agent asks again if it must. Claude treats a cut-off tool call as a rejection (S4) and Pi reopens a dialog's orphan tool call (S3, gap 27); the message addresses both.
  3. If it was idle, only relaunch; it stays `idle`.

  `send` to an interrupted mid-turn agent prepends the same resume message. A Pi `Stopped{RateLimited}` also requires manual continuation with the re-check prefix despite having settled. Its persisted terminal reason and stop intent survive daemon restart even while the old shim is still closing; reconciliation reconnects/drains without changing it to `Running`. Rate limits never create an automatic queue intent or resume automatically; explicit resume/send still respects FIFO capacity. User-stopped/failed agents can also relaunch. Queued stop cancels its intent without creating anything, leaving `parked` (kill: `Stopped{User}`). Explicit resume of a never-launched dispatch prepares its workspace and sends the original task. Queued send refuses rather than bypassing admission or replacing that task. Otherwise stop on a non-running agent changes nothing, except kill on parked marks it stopped. The CLI prints the actual state.
- **Park** (`demi stop`, TUI `space s`): settle or interrupt; cancel open requests (Pi: `extension_ui_response{id,cancelled:true}` per dialog; Claude: interrupt); close stdin; the shim reaps the child; the worker stays on its `SessionRef` as parked. The next send or new delivery relaunches through admission. Directors refuse manual park and attach-release stops rather than parks them; they are exempt from `max_running` (§11 Limits). Parking is memory-only; Pi doesn't warm caches while idle by default (S3). **M2-11:** `[park].idle_minutes` defaults to 20 (positive integer, Q29). Auto-park requires a continuously eligible worker and a fresh harness-confirmed idle sample; busy/queued harness work, open requests, shim/control/prompt/answer receipts, attach leases, pending recipient results or request routes, disconnection and control/harness activity block/reset its monotonic baseline. The production guard reads the existing M2-05/M2-07 registry stores, including reserved/unacknowledged pending batches; errors fail closed. Idle elapsed time is discarded on daemon restart. Auto-park intent persists before closing the harness; parked lifecycle and last activity show duration/time. Send or new delivery relaunches through admission without replaying the task. **Kill** (`stop --kill`, TUI `space x` + `y`) ends as `Stopped{User}`.
- **Failure semantics:** a crash mid-turn is lost work, not corrupt state. There is no effect ledger or exactly-once machinery; tool side effects are the harness's business.

## 5. Daemon API

**Transport.** JSON-RPC 2.0 over `<runtime>/demid.sock`, LF-delimited JSON. The first call is `hello{client, protocolVersion, agentId?}` → `{daemonVersion, protocolVersion, capabilities, notificationSettings}`. A TUI hello also carries the first TUI's transient `desktopEnvironment`; `tui.presence{visible, focusedAgentId?}` updates focus telemetry scoped to that RPC connection. The daemon forgets presence when the connection closes and never persists either value. Types live in `demi-protocol` (`daemon.rs`, `agent.rs`); schemars exports `schema/demi-protocol.schema.json`, and `demi_protocol::ts` generates the bridge's `bridge/src/protocol.ts` from it (a test fails when either is stale; `DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol` regenerates both). Trust is same user, same host: socket mode plus a peer-uid check, no authentication. A connection's successful `hello.agentId` fixes its caller identity. The bridge sends `hello{client:"bridge", protocolVersion:4, agentId}` from Pi's `session_start`; a nested `demi` CLI sends the same identity only when it inherited Demi's matching socket and agent environment. Calls cannot override that identity in `SpawnSpec.parentId` or `SendParams.origin`. The bridge reconnects with backoff after a disconnect.

Served (protocol version 4):
```
hello(client, protocolVersion) -> DaemonInfo
daemon.status() -> {agents, running, pid, uptimeMs}
daemon.shutdown()                                        // the daemon exits; shims keep running
agents.list() -> [AgentRow]   agents.get(id) -> {row, requests}
director.ensure() -> {id, name}                         // idempotent global director; exempt from capacity FIFO (Q43)
 director.new() -> {id, name}                            // fresh session; retains history/children/deliveries
agents.spawn(SpawnSpec) -> {id, name}                    // starting or queued; clients cannot create Role::Director
agents.send(id, text, mode: auto|steer|follow_up) -> {disposition}   // auto: steer if busy, else a new turn
agents.interrupt(id) -> {cleared: [text]}               // the cleared queue (§6 Interrupt)
agents.dequeue(id) -> {cleared: [text]}                 // clear_queue without abort: the turn runs on (M2-17)
agents.stop(id, mode: park|kill)   agents.resume(id)
agents.remove(id, workspace: keep|forget = keep) -> {workspaceId, workspaceForgotten}
agents.commands(id) -> [AgentCommand]  agents.compact(id, instructions?) -> CompactResult
agents.configure(id, model?, thinking?) -> ConfigureResult  agents.models(id) -> ModelsResult
agents.control(id, action) -> AgentControlResult
transcript.get(id, before?: {launch, index}, limit?) -> {entries, cursor?, before, unavailableLaunches}
events.subscribe(ids?, since: {id: cursor}) -> {}        // notifications: event, row, row_removed, resync, lagged
requests.list(agentId?, subtree?)   requests.respond(requestId, response)
attach.begin(id, force) -> {leaseId, argv, cwd, env, unsetEnv, zmxSession}
attach.end(id, leaseId) -> status          attach.status(id) -> {leaseId, state, zmxSession, startedAt, notice?} | null
attach.release(id) -> status
workspaces.diff(agentId) -> String        workspaces.forget(agentId, deleteDir: bool)
```

Attach semantics are in §8 and workspace semantics in §9. Profile and MCP selection resolve in §10; M2-09 serves `mcp.catalog` and applies each persisted MCP selection to launch, relaunch and attach. Spawn `limits` budgets remain rejected (M2-10 implements capacity, not budgets). `harness` must be Pi. A spawn with no `workspace` runs `shared` in its `cwd`; the CLI asks for `isolated` only with `--isolated`. Environment overrides: `DEMI_PI_COMMAND`, `DEMI_SHIM_COMMAND`, `DEMI_ZMX_COMMAND` (JSON argv arrays), `DEMI_RUNTIME_DIR`, `DEMI_RPC_TIMEOUT_MS` (client deadline, default 30 s).

**Protocol 4 serving status** (types in `demi-protocol`): M2-04 binds caller identity/attribution; M2-05 serves wait/result and acknowledged bridge push; M2-06 serves director ensure/new; M2-07 serves subtree requests/answers and acknowledged parent routing; M2-08/09 serve profiles, MCP catalog and immutable launch scoping; M2-10 serves capacity/FIFO; M2-11 parks eligible idle workers; M2-12 serves focus-aware notifications; M2-15 serves slash/session controls.
```
hello(…, agentId?)                                      // bridge identity binding (M2-04)
agents.send(…, origin?: human|director|agent|demi|harness) // demid derives caller origin; request value ignored (M2-04)
agents.wait(ids?, timeoutMs? <= 120000) -> {deliveries} // empty on timeout (M2-05)
agents.result(id, full?) -> AgentResult | null           // {id, name, turn, status, text, truncated, error?, usage?, session?, settledAt}; text capped at 16 KiB unless full (M2-05)
deliveries.claim{deliveries}  (push to a bridge)   deliveries.ack(ids)        // M2-05
requests.claim{requests}      (push to attached parent bridge)  requests.ack(ids) // M2-07
requests.list(agentId?, subtree?)                        // human: any scope; agent: descendants only (M2-07)
requests.respond(requestId, response)                     // owner or descendant; first answer wins (M2-07)
profiles.list() -> {profiles, errors?}                   // M2-08
mcp.catalog(cwd) -> [{name, transport: stdio|http|invalid, source}]          // M2-09
agents.commands(id) -> [{name, description?, source, action}]                            // M2-15; dynamic names preserved verbatim
agents.compact(id, instructions?) -> {tokensBefore?, estimatedTokensAfter?}             // M2-15; refuses if busy
agents.configure(id, model?, thinking?) -> {model?, thinking?}                          // M2-15
agents.models(id) -> {models: [{provider, id, name?, reasoning, contextWindow?}], thinkingLevels, currentModel?, thinking?} // M2-15
agents.control(id, action) -> {kind, data?}                                             // M2-15: stats, name, export, copy
```
A `Delivery` is `{id,workerId,workerName,parentId,turn,status,text,truncated,error?,usage?,settledAt}` (`parentId` is null for human-parented workers returned by wait). Turns count settlements from 1; status is `done|error|aborted|rate_limited|interrupted`. M2-10 produces queued rows; send returns queued when a worker's relaunch/prompt waits for capacity (never for the director, which is exempt). M2-06 ensure/new produces the sole director.

**Target API not yet served** (unscheduled unless a milestone is named): `agents.list(filter?)`; `agents.get(id) -> AgentDetail` (row + profile + launch + workspace + open requests); `agents.send(…, images?)`; `agents.interrupt(id, cancel_queued?)` (Claude, M4); `agents.configure(…, mcp?: [name])`; `events.subscribe(…, kinds?)` and `events.unsubscribe(subscription_id)`; `attach.begin(id, if_busy: wait|interrupt)`, the target form of today's `force`; `workspaces.list(repo?)`; `daemon.shutdown(park)` and `shims`/`rss?` in `daemon.status`.

The Rust types are authoritative; this sketch mirrors them:
```rust
struct SpawnSpec {
    task: Option<String>,                 // None = idle agent (e.g. a director)
    name: Option<String>, role: Role,     // Director | Worker
    parent_id: Option<AgentId>,           // demid fills from caller hello identity
    origin: Option<Origin>,                // demid assigns for the initial task
    profile: Option<String>, harness: Option<HarnessId>, model: Option<String>, thinking: Option<String>,
    tools: Option<String>,                // optional Pi --tools selection, usually from a profile
    cwd: PathBuf,
    workspace: Option<WorkspaceReq>,      // Isolated{base} | Shared | Join{workspace_id}
    mcp: Option<McpSel>,                  // Names(Vec) | Inherit | None; resolved/persisted, launch-scoped in M2-09 (§10)
    env: BTreeMap<String, String>,        // non-secret extras
    limits: Option<Limits>,               // max_turns, budget_usd (still rejected)
    no_queue: bool,                        // dispatch refusal instead of queueing, default false
}   // no permission mode: Claude always runs `auto` (Q17)
struct AgentRow {
    id, name, role, parent_id: Option<AgentId>, depth: u8, harness: HarnessId, model: Option<String>,
    cwd, workspace_id: Option<WorkspaceId>,   // `host` arrives with remote hosts (M5)
    lifecycle: Lifecycle,     // Queued|Starting|Running|Parked|Stopped{RateLimited{resets_at?}|User}|Attached|Exited|Interrupted{reason?}|Failed{message}
    status: RunStatus,        // live, from events (§7)
    usage: Option<UsageSnapshot>, open_requests: u32, subagents_running: u32,
    last_activity: Option<LastActivity{at, summary}>, diffstat: Option<Diffstat{files, added, removed}>,
}
```

**Agent environment** (headless and attached launches): `DEMI_AGENT_ID`, `DEMI_ROLE=director|worker`, `DEMI_PARENT_ID`, `DEMI_DEPTH`, `DEMI_SOCKET`, `DEMI_RUNTIME_DIR`, and `DEMI_HEADLESS=1` on headless launches only (read only by `demi-bridge`; other extensions get no Demi code, Q12). `DEMI_PARENT_ID` and `DEMI_HEADLESS` are set to empty strings when they don't apply, so inherited values can't leak; the attached launch removes `DEMI_HEADLESS`. The bridge and inherited `demi` CLI use `DEMI_AGENT_ID` only when connecting to the exact Demi socket, then demid derives child parent/depth from the connection identity; no registration is needed. The generated Claude `mcp.json` sets these explicitly in the `demi` server's `env`. Claude launches (M4) first strip every inherited `CLAUDE*` variable, or the child stops saving its transcript (Default U, REFERENCE).

**Registry** (SQLite, WAL; `meta.schema_version` 1; an unknown version means a fresh database: no migrations, the old file renamed aside, never deleted). Built (`demi-daemon/src/registry.rs`):

```sql
agents(id PK /*ULID*/, name UNIQUE, role, parent_id, depth, harness, model, cwd, workspace_id, session_ref JSON,
       lifecycle, run_status, last_status_before_interrupt, usage JSON /*latest snapshot*/, stop_intent, spec JSON, created_at, updated_at)
admissions(seq INTEGER PK AUTOINCREMENT, agent_id UNIQUE, repo_root, intent JSON /*NULL once admitted/cancelled*/)
launches(agent_id, n, shim_sock, shim_pid, child_pid, started_at, last_seq, exit JSON, PK(agent_id, n))
workspaces(id PK, repo_root, path, vcs, owned, jj_name, base, base_commit, colocated, state, created_at)
workspace_stats(workspace_id PK, diffstat JSON)     -- settled diffstat
attach_leases(lease_id PK, agent_id, payload JSON)  -- every attach interval
requests(id PK, agent_id, launch_n, native_id, payload JSON, state /*open|answering|answered|cancelled|expired*/, created_at)
request_routes(request_id PK, state /*pending|delivered*/) // one persisted push to the direct parent
deliveries(id PK, worker_id, parent_id, turn, launch_n, settle_seq, payload JSON, full_text,
           state /*pending|delivered|claimed*/, UNIQUE(worker_id, turn), UNIQUE(worker_id, launch_n, settle_seq))
```

M2-10 adds `admissions` under schema version 1: its monotonic sequence is durable FIFO, independent of creation/activity; admitted rows keep only the canonical writer repo. Agent-plus-intent, cancellation and admission lifecycle changes are transactional. M2-05 adds persisted deliveries under the same schema version. Director replacement atomically demotes the old row, reparents direct children and all persisted delivery destinations, and inserts the new director plus its admission/queue intent. Pending request routes resolve their recipient through the child's current parent link, so they move in that same transaction without a second destination column. M2-11 reuses `stop_intent`: legacy `StopMode` strings still decode, and auto-park stores `{mode:"park", autoPark:{idleMinutes,at}}` until its parked lifecycle records the reason. `owned` becomes true only after successful `jj workspace add` and is checked before deletion. Names are explicit or monotonic `w<n>`; remove frees names, while replacement renames the retired director. `spec` persists profile, resolved launch options and parsed MCP selection. **Planned:** host (M5), workspace mode/git branch (M3), request kind and usage history.

**Config.** `$XDG_CONFIG_HOME/demi/config.toml`. Built: `[logs] retention_days` (default 30); `[limits] max_depth` (default 2, integer 0–255), `max_running` (default 8) and `writers_per_repo` (default 3), both positive `u32` integers; `[rate_limit] patterns` (default `429`, `rate limit`, `usage limit`, `quota`, case-insensitive Pi substring matches); `[park] idle_minutes` (default 20, positive integer); `[notify] desktop` and `bell` (both default true); and `[profiles.defaults]` fields `model`, `thinking`, `tools`, `harness`, `workspace`, `mcp`. Malformed TOML or invalid supported values refuse daemon startup; changes apply on daemon restart. Lowering capacity never kills existing agents: new admissions wait. Profile defaults resolve after dispatch/profile/caller defaults. Spawn `limits` budgets remain refused (not part of M2-10 capacity limits). **Planned keys:** `limits.per_account`, `workspaces.root`, `workspaces.default_base` (`trunk()`), `resume.message`, `keymap.*`, `theme`, `harness.<id>.{command, extra_args}`. Profile files are read from `$PI_CODING_AGENT_DIR/agents/*.md`, or `~/.pi/agent/agents/*.md`; Demi does not write them.

**History and paging.** `transcript.get` returns the latest 200 reduced entries by default (`limit` 1–1000), oldest first. The result's `before` is an exclusive `{launch, index}` boundary for the preceding page (null when exhausted); `index` counts the launch's coalesced display entries. Pages merge whole messages and tool updates and never execute logged input. `cursor` is the latest replayed event boundary, independent of the page, for snapshot-then-subscribe. A live launch is served from its actor's in-memory transcript and its log is never decoded; finished launches are reduced from disk on blocking workers, one launch at a time, keeping only the selected page, with no cache or registry side effects. **Limit:** the working set still grows with one launch's size (no persistent index). Missing or pruned logs are listed in `unavailableLaunches`; there is no automatic session-file fallback yet. Hydration only appends to its launch (a full read appends the whole session), so positions stay valid and earlier launches stay pageable. `demi show` pages to the start and names expired launches.

**Log retention.** A sweep runs at startup and hourly. For finished agents, `logs.retention_days` (0 = next sweep) prunes each launch's `events`, `stderr`, `exit` and `launch` files, aged by the exit receipt (Unix seconds) or, without one, the agent's last update. A live shim or active attach lease protects an agent's logs; running/starting/queued/attached rows are never candidates. Rows and names stay until removal. Unknown files, directories, shim locks and harness session files are never pruned.

**Removal.** `agents.remove` refuses a live shim (or held `shim.lock`), an active attach lease, or a starting/running/attached/queued agent. It prunes the launch artifacts and deletes the agent's requests, leases, launches and row, freeing its name. `workspace:keep` (default) leaves the workspace; the CLI then prints the kept path and suggests `jj workspace forget demi-<id>` unless it is already forgotten. A failed workspace whose directory was never created is ignored, so `remove` just prints `<agent>: removed` and `workspace:forget` succeeds; one whose directory exists (demid crashed during `jj workspace add`) still gets the kept-path advice and `forget` refuses. `workspace:forget` is the §9 forget with `delete_dir`. CLI: `demi remove <agent> [--forget-workspace]`.

**Several agents per command.** `demi stop`, `interrupt`, `resume`, `remove` and `forget` take one or more agents and run them in order (a repeated agent runs once; names resolve before any command runs, so an earlier removal can't retarget a later id prefix). One agent behaves as before; with several, each failure prints `<agent>: not <verb>: <error>`, the rest still run, and the command exits 1 with `N of M agents not <verb>`. `resume --all` can't be combined with names.

**Snapshot then subscribe.** Every event carries `agent_id` and a cursor `(launch, seq, idx)`; `idx` numbers the events one log record decodes to. Events demid makes itself have no log seq, so they are avoided: a Pi dialog `timeout` (which Pi resolves silently) expires at the first record stamped at or after its deadline, and demid asks the shim for a `tick` when none comes, so live and replay expire it at the same record. Timers and commands wait until a restarted daemon's replay has caught up. `events.subscribe(ids, since)` registers with the live broadcast before replying, replays after each cursor from demid's per-agent ring (last 10k events, tracking its coverage boundary) or else from the retained launch logs on a blocking worker (same driver and event indexing, never executing logged input, backpressured), then dedupes buffered and live events against the last sent cursor. A missing log yields `resync{id}`, never a silent gap; outbox overflow yields `lagged` and ends the subscription. `row` and `row_removed{id}` drive the tree; interaction events drive the inbox. Synthetic tool/request closes on exit reproduce the same cursors on replay (a final record with no events still anchors them). A logged hydration emits `AgentEvent::Hydrated` first in its record. `Output::QueueCleared` only completes the interrupt RPC and takes no event index.

The TUI subscribes before loading its snapshot and page, buffering and deduping events against them, then never polls. It hydrates once per focus or connection, resubscribes from its last cursor on reconnect or `lagged`, and refreshes on `resync` or a hydration marker (a newer resync invalidates an in-flight page). Transport and push reads never run on the terminal thread.

**Start race and version skew.** A client connects to `<runtime>/demid.sock`; on failure it takes `flock(<runtime>/start.lock)`, re-checks, spawns `demi daemon` (which `setsid`s itself, logging to `<state>/demid.log`) and waits for the socket. The daemon holds a separate `demid.lock` for life, so a second daemon fails at once; the start lock only serializes clients. Only the daemon holding `demid.lock` unlinks a stale socket. `daemon.shutdown` is accepted before `hello`, so `demi daemon restart` works across versions. On a `protocol_version` mismatch the client exits, offering `demi daemon restart`, which parks nothing: shims survive and the new daemon reconnects. There is no shim version check (Round 7): an old shim is left to finish and its agent gets the new shim at its next relaunch; unparsable log lines are skipped.

**Result delivery** (M2-05 built for headless Pi settlements; at-least-once). Only `agent_settled`, never intermediate `agent_end`, inserts a row with the last finalized assistant text, summed finalized assistant usage and normalized status. `(worker, launch, settle_seq)` makes repeated processing idempotent; `(worker, turn)` numbers settlements across relaunches and daemon restarts. Persist before advancing `last_seq`; historical transcript replay/hydration has no delivery side effects. Text is capped at 16 KiB on a UTF-8 boundary for delivery/display; `agents.result(full:true)` returns the stored full text and session reference.

A pending `agents.wait` takes priority over push for covered workers. Absent ids means the identity-bound caller's current descendants (human callers: the whole tree); explicit ids select workers. Default and maximum timeout are 120000 ms; zero is an immediate check. Claims are atomic against competing waits and pushes. In-memory reservations are released on cancellation/disconnect before the response write, and `claimed` is committed only after a successful socket write, not outbox enqueue. The bridge's native `wait` honours Pi's tool `AbortSignal`: it runs `agents.wait` on its own identity-bound connection (a `cli`-kind hello, so it is not a second bridge) and closes that connection on abort or session shutdown, so the tool rejects at once and demid drops the wait's coverage and any unwritten claim; a result settling afterwards goes to push or another wait. **Transport limit:** wait has no application receipt; a successful write followed by a client failure before reading cannot be distinguished from receipt.

Otherwise demid batches pending rows for each parent as `<agent-result id="<worker-id>" name="<worker-name>" turn="<n>" status="…">` blocks. An `error`/`rate_limited` turn carries Pi's error message (`error` on the row; the block body ends `error: <message>`). An idle parent gets a new turn, a busy parent a `follow_up`; headless delivery is marked only on a correlated harness receipt, never a shim write. For an idle parent that is Pi's `started` prompt response. A busy parent's `queued` response is not consumption: the push counts as delivered only when Pi dequeues it (the matching user `message_end`). If the follow-up is removed first — `clear_queue` from an owner interrupt, park or `attach --force`, or the process ending on kill or a rate-limit stop — the row returns to pending and is pushed again to whatever parent can then receive it (at-least-once, as below). An interrupt returns only the owner's own queued texts to the draft (`{cleared}`), never Demi's result/request pushes. A refused push (e.g. Pi refuses prompts while compacting) retries that parent after a capped exponential delay (0.2 s doubling to 2 s), not every 100 ms pump tick. **Limit:** consumption is matched by exact prompt text; a transformed queued prompt would stay unacknowledged until the launch ends and then repeat. An idle parked parent may relaunch only through serialized capacity/FIFO. While queued, its result rows remain pending rather than becoming a second persisted prompt; after admission, the pump retries the batch. Interrupted/failed/rate-limited parents never auto-resume. Human-parented workers have no push. Reservations disappear on daemon restart, and demid cannot inspect or clear Pi's own follow-up queue: if a busy parent's result is still queued there, restart can offer the same stable worker id/turn again and the original and retry may be consumed on separate turns. A crash after consumption but before the delivered mark can also repeat it. M2-06's director prompt instructs it to ignore repeats.

During an active attach lease, demid never writes the session: only an `attached` lease with a live identity-bound bridge receives `deliveries.claim`. The bridge calls `pi.sendMessage` with `triggerTurn:true, deliverAs:"followUp"` (idle starts, busy queues), then acknowledges the offered batch on its matching custom `message_end`. Pi 1.4.0's `sendMessage` is void and hides asynchronous failures; returning from it is not acceptance. The message event means dequeued/processed, not fsync (extension hooks precede session append). Missing acknowledgements remain pending until disconnect/reconnect or lease return; with no bridge they wait for the lease to return. Interactive worker turns themselves are not result sources: hydration remains display-only, as before.

## 6. Adapters

An adapter is a pure codec plus a small driver, so almost everything is tested from fixtures with no processes. The codec never touches a process: demid's per-agent task writes the driver's lines to the shim and feeds the shim's records back. Handshakes and stats polls are ordinary commands (`GetState`, `GetStats`) whose replies come back through `decode` as correlated responses.

```rust
enum HarnessId { Pi, Claude, Acp(String) }
enum SessionRef { Pi { session_file: PathBuf }, Claude { session_id: String, cwd: PathBuf }, Acp { agent: String, session_id: String, cwd: PathBuf } }

// Built for Pi (demi-adapters::command, pi::PiCodec):
enum AgentCommand { Send{text, mode: Auto|Steer|FollowUp, origin: Origin}, Interrupt, Compact{instructions}, SetModel{provider, model},
                    SetThinking(String), SetSessionName{name}, ExportHtml{output_path}, LastAssistantText,
                    Respond{native_id, response: InteractionResponse}, GetState, GetStats, GetCommands,
                    GetModels, GetThinkingLevels, Hydrate }
impl PiCodec {
    fn new(agent_id, launch: u32, session_id, cwd) -> Self;
    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Decoded /*Event(AgentEvent) | Response(PiResponse) | Settled(Settlement)*/>;
    fn encode(&mut self, cmd: &AgentCommand) -> Result<Vec<String>, EncodeError>;  // Pi wire lines, allocating ids; driver returns correlated response ids
    fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent>;  // the logged stdin side: answers, cancels, ids
    fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent>;   // Pi dialog timeouts, driven by log times
    fn next_deadline(&self) -> Option<Timestamp>;
    fn finish(&mut self) -> Vec<AgentEvent>;     // the harness died: close open tools, expire open dialogs
}
// demid sees only these (demi-adapters::driver; Pi: pi::{PiHarness, PiDriver}, which wraps PiCodec):
trait Harness {
    fn id(&self) -> HarnessId;
    fn new_session(&self, agent) -> SessionRef;      // Pi: pi-sessions/<id>/<id>.jsonl
    fn argv(&self, &Launch{agent, session, model, thinking, headless}) -> Result<Vec<String>>;
    fn driver(&self, agent, launch: u32, cwd) -> Box<dyn Driver>;
    fn entry_tail(&self, &SessionRef) -> Option<String>;  // where hydration resumes (Hydration below)
}
trait Driver {   // one launch's codec state
    fn encode(&mut self, &AgentCommand) -> Result<EncodedCommand /*lines, response_ids*/>;
    fn send_id(&self, line) -> Option<String>;   // opaque delivery receipt correlation
    fn decode(&mut self, line, at) -> Vec<Output /*Event | Settled(Settlement) | Accepted{id,result} | Probed | Hydrated(Result<Hydration>) | QueueCleared(Vec<String>) | Control{request_id,result}*/>;
    fn decode_oversized(&mut self, head, bytes, at) -> Vec<Output>;   // an `x` log record
    fn decode_input / expire / next_deadline / finish;  // as PiCodec
    fn is_busy(&self) -> bool; fn has_open_requests(&self) -> bool;
    fn idle(&self) -> Idle /*Confirmed | Unconfirmed: probe with GetState | AwaitingReceipts*/;  // attach release
}
// Send origin is normalized `_meta.demi`, correlated by the adapter from logged input.
// Still to come: images. With Claude (M4), Interrupt{cancel_queued},
// generated files (its mcp.json) and Capabilities. Demi's identity env (DEMI_*) stays in the daemon.
struct Capabilities {   // M4: drives the UI; features degrade, never break
    steer: bool, follow_up: bool, interrupt: bool, compact: Compact /*Instructions|Plain|No*/,
    stats: (bool /*context*/, bool /*cache*/, bool /*cost*/), interactions: Vec<RequestKind>,
    mcp_scoping: McpScoping /*PiExtSnapshot|StrictConfigFile|AcpSession|No*/,
    set_model: bool, thinking: bool, commands: bool, attach: bool,
}
```

Harness behaviour behind each row is in [REFERENCE](REFERENCE.md) (Pi RPC; Claude Code headless).

| | Pi (`pi --mode rpc`; built) | Claude Code (`claude -p` stream-json; M4) |
|---|---|---|
| Launch | `pi --mode rpc --session <D>/<id>.jsonl --session-dir <D> --extension <XDG-data>/demi/bridge/<sha256>/index.ts` plus resolved model/thinking/tools and composed owner/profile addenda (§10), `D = ~/.local/share/demi/pi-sessions/<id>`. All eight embedded sources are installed/verified for every headless/attached launch. Pi uses that exact session path even before it exists; `--session-dir` keeps `/new` and `/clone` in D. Plain Pi and `~/.pi` are untouched. | `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --session-id <uuid>` (later `--resume <uuid>`), `--mcp-config <file> --strict-mcp-config` (§10), explicit `--permission-mode auto` (Q17; owner's default). Strip inherited `CLAUDE*`, then set `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`. Never `--bare` (ignores subscription OAuth); don't send `initialize.supportedDialogKinds` until rendered (absent fails closed). |
| Send | Always `prompt{message, streamingBehavior}`: `"steer"` for steer/auto, `"followUp"` for follow-up (ignored when idle). Never the `steer`/`follow_up` commands on an idle agent: they queue without starting a run. | User message with Demi's `uuid`, `priority:"next"` (steer) or `"later"` (follow-up); never `"now"`. `cancel_async_message` withdraws one. |
| Receipts | Correlated `prompt` dispositions (`started`, `queued`, `handled`); `handled` is not an idle signal because extensions can start independent work. `queue_update` carries the full queue. | `command_lifecycle` per message, keyed by Demi's uuid |
| Interrupt | Cancel every open dialog (`cancelled:true`), then `clear_queue`, then `abort` (`abort` alone cancels neither). The cleared texts return to the originating agent's draft: `Output::QueueCleared` → `agents.interrupt` `{cleared}` → that agent's TUI draft (never another's); `demi interrupt` prints them. Interrupts no client waits on (a park, `attach --force`) drop them (Default V). Demi's own queued result/request pushes are never returned as draft text; they go back to pending (§5). | `interrupt{cancel_queued?}`: one `ctrl+c` keeps the queue (it runs next), two cancel it. |
| Stats | `get_session_stats` (context %, cache, cost), cheap mid-turn | `result.usage` per turn; `get_context_usage` at turn ends and on demand, never on a timer; `rate_limit_event`; `get_usage` tolerantly |
| Status | `agent_settled{aborted}` is the edge; `get_state.isStreaming` | `session_state_changed` drives status, not Demi's sends: background completions start **autonomous turns** (gap 20) |
| Compact | `compact{customInstructions}` (manual Pi compaction first aborts an active run); Demi refuses a busy compact before sending the RPC. | `/compact` prompt; `compact_boundary` |
| Questions | `extension_ui_request` select/confirm/input/editor; an optional `timeout` auto-resolves with no event (`_meta.demi.timeoutMs`, §5) | `can_use_tool` (permissions and AskUserQuestion); `control_cancel_request` withdraws one |
| MCP | the owner's `mcp` extension (§10) | strict config file (§10) |
| Attach | `pi --session <file> --session-dir <D>` (§8) | `claude --resume <id>` from the recorded cwd (§8) |
| Hydrate | `get_entries{since?}` from relaunched headless Pi (Hydration below) | the transcript JSONL leaf walk (REFERENCE, Default S) |
| Session lock | none; the lease enforces it | none; a second writer forks the session, so check `claude agents --json` before resume or attach and refuse with a notice (Default W) |

ACP (later) maps `session/prompt`, `session/cancel`, `session/update`, `session/request_permission` and `elicitation/create` almost one-to-one onto §7; it has no steer or follow-up, MCP goes through `session/new.mcpServers`, and `attach` depends on the agent.

**M2-15 slash commands and session controls.** `agents.commands` combines Pi's live `get_commands` entries (extension, skill and template invocation names are preserved exactly, including duplicate suffixes) with Demi-run built-ins. Each command has a normalized action: forward the original prompt, compact, configure model/thinking, operate on session name/stats/export/copy, or refuse as attach-only. Pi-screen-dependent commands and shell syntax are never sent as model prompts; dynamic `custom()` entries are checked against the discovered command catalog before direct `agents.send`. If a slash send has no live catalog, demid first asks Pi for commands, then validates and only then sends the prompt. Unless Pi's catalog has a dynamic command of the same name, demid refuses every Demi-run built-in spelling (`/compact`, `/model`, `/thinking`, `/name`, `/session`, `/export`, `/copy`) as a prompt, since Pi would pass it to the model as text. The TUI completes slash prefixes with Tab, dispatches built-ins locally and forwards extension/skill/template prompts; a slash input submitted before the focused agent's catalog has loaded waits (draft kept, "Loading slash commands" shown) and runs against the catalog when it arrives, provided the draft is unchanged. The model/thinking picker and CLI `compact`/`model`/`thinking` ask Pi via correlated RPC. A successful `agents.configure` records Pi's reported effective model/thinking as the agent's launch selection (row `model`, persisted spec) and publishes the row, so park/resume, send-relaunch and attach pass the new `--model`/`--thinking` rather than overriding Pi's session choice with the original flags; agents dispatched later by that agent inherit the new selection as their caller default (director behavior confirmed by Q44). Refused prompt controls retain the editor draft. Busy `/compact` is rejected because Pi aborts the active turn; queued follow-ups remain Pi-owned. No agent loop, provider client, compaction implementation or harness UI is added.

**Codecs** are reducers holding just enough state to reassemble streams (open message id, tool-argument buffers, block indexes).
- **Pi:** `message_update` deltas → message/thought chunks; tool execution events → tool calls; `agent_settled` → idle; `compaction_*` → compaction markers; `extension_ui_request` → an interaction, notice, widget or status line (a `setStatus` with no text clears its key); the `role:"system"` `message_end` opening a session's first run is hidden; an assistant error and exhausted retry are held until `agent_settled`: aborted settles are interruptions, matching non-aborted errors become normalized `RateLimited` status, and other errors produce one failure notice. The configured rate-limit patterns and wire parsing live only in the adapter.
- **Claude (M4):** `stream_event` deltas → chunks; `assistant`/`user` → finalized items; `tool_use`/`tool_result` → tool calls nested by `parent_tool_use_id`; `result` → usage and a turn boundary; `can_use_tool` → an interaction, `control_cancel_request` → its `Cancelled` close; Demi's own echoed `control_response`s are ignored; a `system/task_notification` turn is ordinary, with `origin: Harness`. Own serde types (about 500 lines, after the TS SDK's `SDKMessage`) with `#[serde(other)]` and a `raw` fallback.
- **Duties from S1:** synthesize a diff for Claude's Edit (snippet-relative from `old_string`/`new_string`, or `structuredPatch`); make paths cwd-relative; strip Read's `cat -n` gutter; always close tool items, even on interrupt.
- **Pi driver** (requirements from the owner's `subagent/rpc.ts`, confirmed in S3): LF-only framing, an 8 MiB record cap, skip huge `agent_end`, keep a stderr tail (§4 Exit classification), TERM → KILL on shutdown. The cap lives in the shim, Pi's only stdout reader, so the log, the live reader and every replay stay bounded with no second check. `Driver::decode_oversized` gets each `x` record: an oversized `agent_end` (prefix `{"type":"agent_end"`) is skipped, since its messages were streamed and `agent_settled` ends the turn; an oversized `get_entries` answer fails that hydration with one transcript notice ("couldn't load Pi's session after attach", with the size), the lease `failed` with that reason and the agent idle; any other becomes a "dropped an oversized Pi record" warning with its size and first 200 bytes, its content lost (an oversized `tool_execution_end` leaves the tool to close as failed at settle).

**Tool classification** is data, not code; unknown tools get the generic compact row.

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

**Hydration.** The transcript of a session Demi ran comes from its shim logs when they cover the whole session, otherwise from the harness's session file (the Hydrate row; Default S; the fallback for expired logs is not built yet). Turns made while attached are never in them, so after every attach the transcript re-hydrates from the harness. Pi hydration is **display-only**: nothing hydrated is sent back to Pi. After the RPC writer exits and before the TUI starts, `Harness::entry_tail` stores the session file's last complete entry id in the persisted lease as `since`. After the TUI exits, the relaunched RPC Pi answers `get_entries{since}`, and the adapter walks the raw parent chain back from `leafId` to `since` and appends that suffix (pre-compaction messages kept; compaction entries become completed compaction markers; shown `custom_message` entries become notices). Demi sends no navigation commands, so `leafId` is the last entry it sees; if the walk misses `since`, the user navigated and typed in the TUI, and the new branch is appended after a "branch changed in Pi" `Notice`. With nothing saved before the attach there is no `since`, and the whole branch is read once (Pi has no limit or reverse query). Demi reads only the session it launched (§8). Request ids are plain `d<n>`, and the logged request's `since` decides suffix or full read, so replay and paging rebuild the same display without a new read. Only a `resuming` lease hydrates. Checked statically against Pi 1.2.0 and 1.4.0 (M2-01) and the fake; attach and return ran live on 1.4.0 in the 2026-10-30 dogfood.

**Testing.** Codec tests snapshot `fixtures/<harness>/*.jsonl`; recording fixtures needs the owner's authorization. The scripted fake harness (after the owner's `subagent/fake-rpc.ts`) drives shim, daemon, attach and PTY tests in `demi-it` with no network or credentials, under a temporary HOME and `JJ_CONFIG`; workspaces are tested on disposable jj repos (counts in [M1.md](M1.md); no CI, Round 7). Limits: the five recorded Pi fixtures hold only `bash` and `ask_user_question` tools and no thinking or compaction, so those paths and edit diffs are untested from real records (the streamed `thinking_delta` mapping has no test at all); the separate synthetic Pi 1.4.0 compatibility fixture tests `stopReason:"aborted"` but is not a live recording. The fake drains all busy steers at once (Pi's default is one at a time) and never loads an existing session (so gap 27 can't be reached); attach tests use a Python fake zmx and interactive host.

## 7. Normalized vocabulary

Every layer above the adapters speaks one ACP-shaped vocabulary, extended with steering, stats, widgets and compaction. **Default R:** `demi-protocol` uses `agent-client-protocol-schema =1.12.0` (types only, not the connection runtime) for transcript items, live updates (`SessionUpdate`: message/thought chunks, `ToolCall`/`ToolCallUpdate` with `ToolKind` and `Diff`, `Plan`, `UsageUpdate`, `AvailableCommandsUpdate`, `SessionInfoUpdate`), permission requests and elicitation forms. Demi-only data (rows, lifecycle, leases, the daemon API) stays Demi types. Unstable ACP features stay off unless needed.

- `AgentEvent` = `Update(acp::SessionUpdate)` | `Status{status, detail}` | `Usage(UsageSnapshot)` | `Widget{key, lines?}` | `StatusLine{key, text?}` | `InteractionOpen(InteractionRequest)` | `InteractionClose{request_id, outcome: Answered|Cancelled|Expired}` | `Hydrated` | `Raw(json)`. `Hydrated` tells clients to refresh `transcript.get`; it is not content. `Raw` is for debugging.
- `RunStatus` = `Starting | Idle | Thinking | Tool | WaitingInput | Compacting | Retrying | RateLimited | Error` (a Demi type: ACP's state updates are unstable). `UsageSnapshot{input, output, cache_read, cache_write, cost_usd?, context?: {used?, window, percent?, auto_compact_at?}, model?, at}` (ACP's `UsageUpdate` has no cache counters).
- `_meta.demi` (`DemiMeta`) carries exactly `origin` (Human|Director|Agent|Demi|Harness): human, director and worker sends are attributed from the caller identity; explicit `demi resume` prompts use `Demi`, while a resume prefix attached to an external send keeps that caller's origin. It also carries `multiline`, `parentToolCallId`, `toolKind` (delegate, todo, mcp, question: kinds ACP lacks) and `timeoutMs`.
- Pi does not propagate `_meta` from a `prompt` command. The adapter treats outgoing origin as a shim-log annotation and correlates exact prompt text to normalized `UserMessageChunk._meta.demi.origin`. Correlation survives Pi queue delivery, live-launch replay and finished-launch paging; refused/handled/cleared prompts are removed. It does not assume receipt order equals delivery order. **Limit:** transformed or unlogged input (including attached-session hydration), and identical outstanding texts from different senders, have unknown origin rather than a guessed one. This metadata is Demi display/API data, not persisted into Pi's session or model context.
- Streaming text is message/thought chunks keyed by message id (`L<launch>m<k>` for Pi); tool calls are `ToolCall` then `ToolCallUpdate`s. `TranscriptEntry{at, update}` is one coalesced item, built by `demi_protocol::transcript::Transcript`.
- An unknown `sessionUpdate` tag fails the whole event, so client and daemon must share a protocol version (`hello`).

The registry stores each agent's latest `UsageSnapshot` and status. Demi keeps no second conversation copy: only the live launch's transcript and ring are resident (§4, §5 History).

**Interaction requests** form one inbox across all agents. They decode as ACP `RequestPermissionRequest` or form `CreateElicitationRequest` (`demi_protocol::interaction`); Pi dialogs are one-property forms whose `answer` is an enum (select), boolean (confirm) or string (input; editor adds `multiline`). Each carries the harness's `native_id` for the reply and any harness-imposed `timeoutMs`.

| Source | Kind |
|---|---|
| Pi `extension_ui_request` select/confirm/input/editor | the same. The `ask_user_question` RPC fallback arrives as a sequence: a select with options like `"1. red — Choose red."` plus `"Type something."` (leading to an input); multi-select as an input with numbered options and placeholder `"1,3"`. |
| Claude `can_use_tool` (M4) | Permission: allow / allow always / deny, message, updated input |
| Claude `can_use_tool` for `AskUserQuestion` (M4) | Questionnaire (multi-question, multi-select, previews); answers go back in `updatedInput` |
| Claude `elicitation`, ACP `elicitation/create` | Form (`Accept`/`Decline` + content) |
| ACP `session/request_permission` | Permission |

Open requests persist in the registry across restarts, set the agent to `WaitingInput`, and raise a notification (§12). They never expire on a Demi timer (Q10, Q35): a parent answers or escalates, and the owner can always answer; any agent's parent may answer. A harness-imposed timeout is different: Pi resolves it silently, so demid closes the request `Expired` at the deadline (§5). Requests close `Cancelled` when the harness withdraws them or Demi cancels them on interrupt, park or attach; a later answer is ignored by the harness.

**Interaction routing** (M2-07). Each open request remains in the owner's inbox and has one persisted route to its direct agent parent; a human-parented request has no push. A running or parked parent receives a headless follow-up through the correlated prompt receipt path. During an attached lease, only its live identity-bound bridge receives `requests.claim`; it calls `pi.sendMessage` with `triggerTurn:true, deliverAs:"followUp"` and acknowledges the exact request batch on its matching custom `message_end`. As with result delivery, this is processing acceptance, not durable session append. Headless routes are marked delivered only after the correlated Pi prompt receipt; attached routes remain pending across disconnect and daemon restart until their matching bridge acknowledgment. Once the delivered state is persisted, a route is not pushed again; a crash after acceptance but before that mark can reoffer the same stable request id, so routing is at-least-once. `inbox` lists the caller's descendants (or selected descendants), while the owner can list all requests or filter by agent/subtree. `agents.get` follows the same scope for `AgentDetail.requests`: an identity-bound caller gets an empty list for a non-descendant (the row and its open-request count are unchanged). This keeps the native surfaces consistent; it is not an access control, since agents run with the owner's authority. `answer` and `requests.respond` accept only the owner's requests or an agent's descendants. An atomic `open → answering` claim serializes owner/parent races; a refused harness write restores `open`, and accepted answers are never overwritten by a later close event. A second answer returns `already answered`.

## 8. Attach

Neither harness can attach a TUI to a running headless process or locks its session file, so each agent has one **control lease**: exactly one process drives the session at a time.

```
headless ─attach.begin─▶ releasing ─child exited─▶ attached ─TUI exited─▶ resuming ─▶ headless
```

States `releasing`, `attached`, `resuming`, `completed`, `failed` are persisted in `attach_leases` before each external step. zmx sessions and receipts are named per lease (`demi-<id>-<lease>`, `attach.<lease>.exit`). The host contract is in [`crates/demi-daemon/ATTACH.md`](../crates/demi-daemon/ATTACH.md).

- **Begin.** `attach.begin(id, force)` returns `{leaseId, argv, cwd, env, unsetEnv, zmxSession}`; the client suspends its UI, runs `argv` with `cwd`, merges `env` and removes each `unsetEnv` key. Begin is refused for a `failed` agent, naming its reason and the way out (`send`/`resume` relaunches it, or, when its workspace failed or was forgotten, `demi remove` and dispatch again), so a failed attach can't erase why it failed. A parked/stopped dispatch cancelled before its first launch also refuses attach with `demi resume <agent>` advice: its workspace must be prepared before any interactive launch, never silently replaced by the source cwd. A second begin during release is refused and names `demi attach --release <agent>`; during return it says to retry; begin on a live `attached` lease returns the same lease.
- **Release.** By default wait for idle: open dialogs stay answerable through `requests.respond`, and `agents.interrupt` ends the wait. `force` cancels dialogs, clears the queue and aborts up front (the queue is dropped). Stdin is closed only after every logged prompt's own receipt and then an idle `get_state` sampled after them (Pi handles RPC commands concurrently); a missing receipt keeps waiting. While a lease is active, `send`, `stop`, `kill` and `resume` are refused. A daemon restart during the wait keeps waiting under the persisted lease and closes stdin only once the replayed codec confirms idle; once the turn settles the zmx session is created with no client, as when the TUI quits during a wait. **Cancel:** while stdin is still open, `attach.release` cancels the wait: the lease ends `failed` ("attach cancelled by the owner before the turn settled") and the agent keeps running; after stdin closes it is too late, and release refuses. The CLI announces a wait on stderr (the turn, or an open question to answer first) and turns Ctrl+C, a hangup or SIGTERM during it into that cancel; when it is too late, Ctrl+C attaches anyway, so it never leaves a hidden attached Pi. The TUI's Ctrl+C still interrupts the selected agent, and its `q` leaves the wait pending.
- **Attached.** demid creates and watches the zmx session; the client only attaches. The human can detach (`ctrl+\`) and come back. The launch omits `DEMI_HEADLESS`. `attach.end(id, leaseId)` only reports fresh status after the client returns (it checks zmx and the lock itself, so after Pi exits it says `resuming` or `completed`); it never ends the lease, and an old lease id is refused. The transcript is **paused** and catches up on exit (Round 7: intended; live tailing dropped).
- **Writer exclusivity** (Round 6 B) is the lease plus `agents/<id>/shim.lock`. Inside the zmx session, `demi attach-exec --lock … --exit … -- <pi argv>` takes the lock non-blocking (exit 125, Pi never started, if held), runs interactive Pi as a foreground child with default SIGINT/SIGQUIT/SIGHUP (ignoring them itself while it waits), and atomically writes `{code, signal}` to the receipt. The adapter supplies the same installed and verified `--extension` source for this attached argv as for headless launches. The lock fd is close-on-exec and the kernel drops it if the helper dies, so there is no PID judgement or state to clean by hand. While a lease is `attached`, a held lock means the helper; a late zmx create whose helper loses the lock to an RPC shim never starts Pi. Coordination only, not a security guarantee.
- **Return.** A gone session plus a free lock ends the attach: `resuming` relaunches idle headless Pi on the same `SessionRef` and hydrates (§6); no task or resume prompt is sent; a missing receipt adds a notice. A live session or held lock retains the lease; so does a zmx probe error. `attach.release(id)` (`demi attach --release <agent>`) is also the escape hatch for a stuck lease: refused while `shim.lock` is held or zmx lists the session (a probe error alone doesn't block it); otherwise the lease is `failed` and a worker is `parked` (a director is stopped). Limit: a demid restart after stdin closed can let a cancel succeed while the harness exits, leaving the agent `exited` or `interrupted` rather than attached.
- The idle gate and hydration belong to the harness (`Driver::idle`, `Harness::entry_tail`); the lease and zmx stay in the daemon.

**zmx contract** (zmx 0.8.1, S3; facts in REFERENCE › Terminal tools). Every call runs with `ZMX_DIR=<runtime>/zmx` (keeps Demi's sessions apart from the owner's) and `ZMX_SESSION` **unset**.

| Step | Command |
|---|---|
| create (demid) | `zmx attach --labels demi_agent=<id> demi-<id>-<lease> <demi> attach-exec --lock <agentDir>/shim.lock --exit <agentDir>/attach.<lease>.exit -- <pi argv…>` with null stdin, no shell, no `--` before the session name; the client returns at once and Pi runs in a zmx PTY. Not yet run under real zmx (gap 25). |
| attach (client) | `zmx attach demi-<id>-<lease>` in the foreground (`space a`, `demi attach`); a kitty tab (`space A`) is M3. `ctrl+\` detaches; the session survives. |
| exit watch (demid) | Poll `zmx list` (timeout-bounded, every 250 ms) for the whole attach; the session disappears about 1 s after Pi exits. Not `zmx wait` (exits 1, losing the code; hence the receipt) and never `zmx run`. |

**Session switches while attached: unsupported** (Round 7). Demi always continues the session it launched: it loads no session-trace hook, does no drift detection and never changes an agent's `SessionRef` after an attach. After `/new`, `/resume`, `/fork` or `/clone` in Pi, that work stays in Pi's files but isn't shown, and the next headless launch reopens Demi's own file. A `/tree` move inside Demi's own file is shown (§6 Hydration). Claude (M4) starts from the same rule; decide then whether to detect a `/resume` or fork.

**Claude (M4).**
- Resume from the recorded cwd: session ids are namespaced per project dir.
- Trust: headless `-p` never shows the trust dialog, but an interactive attach in an untrusted dir does (facts in REFERENCE). Owner (Q30, Q34): no setup command. **Proposal:** before an attach, read `~/.claude.json`; if neither the cwd nor an ancestor is trusted, ask once in the TUI ("Trust <workspaces root> for Claude?") and on yes write that root's `hasTrustDialogAccepted: true` (re-read, atomic replace, re-check afterwards, since running Claude processes rewrite the file); on no, attach anyway and let Claude ask. Demi writes `~/.claude.json` only after that explicit yes. Shared-mode agents use their repo's trust.
- A second writer forks the session (§6), so attach and resume check `claude agents --json` first.
- **Background tasks (gap 20):** `attach.begin` waits only for the current turn. If background tasks still run (`background_tasks_changed`), offer: attach anyway (the interactive TUI resumes the same session), keep waiting, or interrupt.
- Agents without a TUI (`attach: false`, Q20) hide `space a`/`A` and offer only the workspace terminal and editor.

Live attach would need an upstream feature that connects a TUI to a running RPC process (none exists), screen-scraping every agent in a PTY, or Demi owning terminal emulation; all rejected. Steering and answering without attaching cover most reasons to attach.

## 9. Workspaces

A workspace is separate from an agent: several agents can share one (an implementer and a reviewer), and it outlives them until landed. Conceptually `Workspace{repo_root, path, vcs: Jj|Git|None, mode: Isolated|Shared, owned, jj{name, base_commit, colocated} | git{branch, base_commit}, state: Active|Review|Landed|Abandoned|Forgotten}`; the built table is in §5 Registry.

| Task shape | Mode |
|---|---|
| writes code, possibly alongside other writers | isolated |
| read-only (scout, review, research; Default H) | shared, no workspace |
| "continue in w3's workspace" | join (`agents.spawn` only; no CLI flag yet) |
| directory is not a repo | shared (a warning badge is planned); an `--isolated` dispatch there fails |

The profile sets the default (M2) and the dispatcher or human overrides it; in M1 a dispatch is shared unless `--isolated`.

**jj** (a colocated git + jj repo counts as jj; detected with `jj root`):

| Operation | Behaviour |
|---|---|
| Create | `jj --config snapshot.auto-update-stale=false workspace add [--colocate] --name demi-<id> -r <base commit> <path>`, under `~/.local/share/demi/workspaces` (Default F). `--colocate` is passed when the source repo is colocated, making the workspace a real git worktree too (jj 0.46.0); otherwise a plain jj workspace. `<base>` defaults to **`trunk()`** of the target repo (Q5), any revset may be passed through CLI `demi dispatch --base <rev>` or the native `dispatch` tool's `base` argument, and it is resolved to one commit, stored as the diff base so a moving trunk doesn't change the diff. Passing `base` through either surface implies an isolated workspace; the bridge refuses combining it with `workspace: shared` or `join:<id>`. A base resolving to the root commit is refused with a hint naming both interfaces. **Nested dispatch** (Q38, Round 6 A): when the inherited parent identity and cwd identify a Demi workspace, an isolated child with no child-supplied base snapshots the parent, runs `jj new` there and bases the child on frozen `@-`, running creation from the parent workspace. An omitted child workspace inherits the parent's workspace mode, but not its per-dispatch base; an explicit child base wins and skips the checkpoint. Shared and join selections retain their existing semantics. The child is grouped under the owning repo. |
| Observe | On settle and on exit, `jj diff --from <base commit> --to @` inside the workspace snapshots it and persists the diffstat, so `jj diff -r demi-<id>@` from the owner's repo sees the edits. `workspaces.diff` / `demi diff <agent>` returns the git-format diff and refreshes the diffstat. Queries against the owner's repo use `--ignore-working-copy`, except `jj workspace add` (jj 0.46 refuses it), so a non-nested create snapshots the owner's checkout like any jj command. |
| Land | **Owner only** (Q14, Q37): no land action in Demi; directors may create workspaces but never merge. Conflicts are jj conflicts; resolving one is a dispatchable task. |
| Forget | `workspaces.forget` / `demi forget <agent>` refuses while any user of the workspace (a member, or an agent whose cwd is inside it) is queued, starting, running, attached or interrupted, or has a live shim or lease, and names them. Parked, stopped, exited and failed agents don't block it but can't be relaunched afterwards. It first snapshots, so unsaved edits survive as a visible commit, then forgets and keeps the directory. `--delete-dir` (also later, or for a directory already deleted by hand) deletes only a Demi-owned path under its workspaces root; with it a failed snapshot refuses. Offered, never automatic (Default I). |
| Stale (M3) | Surface it and offer `jj workspace update-stale`, never mid-turn. Until then the owner must not move a bookmark onto, or squash out of, a live agent's working-copy commit (DOGFOOD step 7). |
| Concurrency | The op log merges concurrent operations; never point two writers at one change. |

Not built: the not-a-repo badge and a configurable workspaces root.

**git-only repos (M3, Q15;** in M1 the agent goes `failed`**):** before the first isolated dispatch into a repo without jj, ask whether to run `jj git init --colocate` (never without a yes); on yes everything above applies. On no: create `git worktree add -b demi/<id> <path> <base>`, observe `base..demi/<id>`, land by the owner, forget with `git worktree remove`.

Claude is started *in* Demi's workspace; Demi never uses `claude -w` and doesn't route Claude's `WorktreeCreate` hooks to jj (Default M). Build caches are a per-repo opt-in env (Default G). Don't share one Cargo `target` dir across jj workspaces of the same repo: Cargo then reused another workspace's compiled crate when the local source was older, giving wrong builds and tests (REFERENCE › Crates and libraries); each workspace builds into its own `target/`.

## 10. Profiles and capabilities

**Status: M2-08/09 built and independently reviewed; owner live dogfood remains.** The reviewed MCP flag (`uprqvysv`) is deployed on 2026-11-01: `~/code/pi-extensions` local `master` at `uprqvysv`, the checkout Pi loads (not pushed). Demi reads profiles from `$PI_CODING_AGENT_DIR/agents/*.md`, defaulting to `~/.pi/agent/agents/*.md`. The agent directory is resolved once at daemon start the way Pi 1.4's `getAgentDir()` does: unset or empty means `~/.pi/agent`; exactly `~` or a leading `~/` is expanded against `HOME` (`~user` is not); a local `file://` URL becomes its path. Pi leaves any other relative value relative to its own process cwd; Demi anchors it to the daemon's cwd. The resulting absolute directory is used for profiles, the global MCP catalog and the owner addendum, and is passed to every Pi launch as `PI_CODING_AGENT_DIR`. `profiles.list` returns valid summaries and per-file errors without failing because one file is malformed. Profile and MCP selections resolve and persist; MCP selection and the dispatch-time environment snapshot apply to every headless/relaunch/attached Pi process. Missing snapshots and explicit names/none mask daemon-startup MCP state. Spawn `limits` budgets remain refused (capacity limits are separate). Only Pi is currently launchable; other harness ids parse as profile values but are refused at spawn.

Demi doesn't implement capabilities; it **chooses a loadout** (model, tools, MCP servers, skills, permission posture) and passes it at launch, so contexts stay lean and caches warm.

**Profiles** reuse the owner's Pi agent files and parse frontmatter keys `name`, `description`, `model`, `thinking`, `tools`, plus Demi keys `harness`, `workspace`, `mcp`. Unknown keys are ignored; scalar fields accept strings, while `tools` and `mcp` also accept flow or indented block lists. As with the owner's subagent loader (which uses Pi's YAML 1.2 core-schema parser), an unquoted scalar that YAML types as a boolean or number (`true`, `False`, `42`, `0x1F`, `1.5e3`, `.inf`, …) is a per-file error for a recognized string field or list element; quoted forms (`'42'`, `"true"`) are strings. Malformed files are returned with their source path and message. Launch fields resolve dispatch call → selected profile → caller defaults → `[profiles.defaults]` config → field default (`inherit` for MCP). For **model and thinking**, a caller's persisted resolved selection (including a successful Demi `/model` or `/thinking` change) is the caller default: precedence is explicit dispatch → selected profile → parent's persisted selection → `[profiles.defaults]` → absent/harness default. Config fills a missing parent selection; it does not override one. A profile or explicit dispatch can override the parent. Workspace is the exception for a director caller: the director's own shared placement is not inherited, so its workers take the profile's, then `[profiles.defaults]`'s workspace, else shared. The profile body is an ordered system-prompt addendum. `demi dispatch --profile` and the bridge `dispatch` tool's `profile` select the same profile; explicit dispatch options win. Pi `--model`, `--thinking`, and `--tools` are passed on launch, relaunch and attach. Pi 1.4.0 also activates extension tools a resumed branch never added or removed unless registered `defaultActive: false`.

Supplying `--append-system-prompt` suppresses Pi's own `APPEND_SYSTEM.md` discovery. Demi composes the owner addendum followed by the profile body in a content-addressed file under `$XDG_DATA_HOME/demi/pi-system-prompts/`, then passes that path on every Pi launch. It prefers the project's `.pi/APPEND_SYSTEM.md` only when the cwd is trusted: an explicit Pi trust override in the `DEMI_PI_COMMAND` prefix (`--approve`/`-a` or `--no-approve`/`-na`; the last one wins, as in Pi's parser) applies first, otherwise Pi's saved trust store or `defaultProjectTrust = "always"` decides; otherwise it uses the agent-directory `APPEND_SYSTEM.md`. **Limit:** a Pi `project_trust` extension hook is not introspected, so an extension-only trust decision may not be reflected in this composition. The generated content file is Demi-owned state and is not currently pruned.

**Snapshot boundary.** The resolved scalar options (model, thinking, tools, MCP selection, workspace) are fixed in the agent spec at dispatch; the only later change is a successful `agents.configure` (`/model`, `/thinking`), which rewrites the spec's model/thinking (§6). **Limit:** a model or thinking change made inside attached Pi (its own `/model`) is not read back, so the next headless launch passes the spec's `--model`/`--thinking` and reverts it; switch from Demi's input to keep it. The profile **body** is not: every launch (relaunch after park, send-to-relaunch, attach) re-reads the profile by name and recomposes the addendum, so a body edit applies to the next launch, and deleting or renaming the profile file makes an existing agent's next launch fail with `no valid profile named …`.

```yaml
name: implementer            # existing keys: name, description, model, thinking, tools (Pi allow-list)
model: anthropic/claude-sonnet-4-6
thinking: medium
tools: read, edit, write, bash, grep, find, ls, todo
harness: pi                  # Demi keys: pi | claude | acp:<id>
workspace: isolated          # isolated | shared | inherit
mcp: [linear]                # names | inherit | none
skills: [quick-review]       # skill scoping is Later (Default K)
# body: system-prompt addendum
```

**Pi tool allowlists (M2-04, profile resolution M2-08).** `SpawnSpec.tools` carries an optional Pi `--tools` selection, persisted with the agent and passed on every headless, attached, and resumed launch. A plain-name allowlist appends `dispatch`, `send`, `agents`, `stop`, `wait`, `result`, `inbox`, and `answer` (deduplicated). Modifier-only lists pass unchanged. Demi rejects a mixed plain-name/modifier list before recording the agent, with a clear error, rather than waiting for Pi startup to reject it.

**MCP scoping (M2-09).** `mcp.catalog(cwd)` reads `$PI_CODING_AGENT_DIR/mcp.json` (default `~/.pi/agent/mcp.json`) plus `<cwd>/.mcp.json`, with project entries winning by name. It is read-only and never connects or authenticates. Entries with no usable `command` or `url` are returned as `invalid`; malformed JSON or a malformed top-level `mcpServers` shape returns a path-bearing RPC error instead of silently hiding the source. A selection is a list of names, `inherit` (the parent's *currently enabled* set, snapshotted at dispatch) or `none`; fields resolve dispatch → profile → caller's resolved defaults → `[profiles.defaults]` → **default `inherit`** (Default J). `demi dispatch --mcp` and the bridge `dispatch` tool accept comma-separated names, `inherit` or `none`. Explicit names and none are launch flags; inherit omits the flag. The generic environment-provider registry is read at dispatch, and the returned environment is persisted with the agent; no provider value is borrowed from demid's startup environment. If inherit has no parent snapshot, Demi passes no enabled-server knowledge: the MCP extension follows its ordinary saved-session/new-session behavior (restored branch selection when available; otherwise all off). In the external MCP extension, explicit `--mcp` is reapplied on each `session_start` (startup/reload/new/resume/fork) and may undo later panel changes; `/tree` navigation adopts the target branch's saved state. This is an initialization selection, not a permanent denylist.

| Harness | Delivery |
|---|---|
| Pi + the owner's `mcp` extension | **Names (Q12, gap 14):** the extension's `--mcp <name,…>` flag enables exactly those configured names, ignoring saved state; unknown names warn and are skipped. Empty value selects none. **`inherit` (gap 29):** `demi-bridge` generically reads `Symbol.for("pi-extensions.subagent.environment-providers.v1")` at dispatch time and persists the returned environment with that worker. It does not import the MCP extension. The provider's `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT` carries names plus config hashes, no credentials; the extension consumes it even if an explicit flag overrides it. Identity matches restore the enabled set; mismatches are not enabled. The adapter sends the same resolved selection to headless, relaunched and attached Pi processes. If no snapshot is present, the extension uses its normal session behavior; Demi never invents parent state or uses a daemon-startup snapshot. Matching/mismatched hashes and explicit overrides of valid snapshots are covered by mocked host/config tests; live Pi/network behavior remains unverified. The extension reapplies explicit flags on `session_start`, while `/tree` restores branch state, so this is not a permanent denylist. Pi's native `pi mcp` is not used. |
| Claude | Write `agents/<id>/mcp.json` with the selected servers plus `demi` and pass `--mcp-config <file> --strict-mcp-config`, which drops project, claude.ai connector and plugin servers (S4). Plugins, user hooks and CLAUDE.md still load, as intended (Q31). For a Claude director, `inherit` means its `mcp_status` set. |
| ACP | `session/new.mcpServers` |

MCP OAuth is per harness, and a first use opens a browser on the daemon host; Demi shows "needs auth" rather than hiding it, and shows browser-opening extensions as a notice (Default L).

**Skills and commands.** Harnesses discover skills themselves (Pi `get_commands`, Claude `system/init`); Demi offers them as `/` completions. TUI-only built-ins (Pi `/settings`, `/tree`) need an attach.

**Permissions.** No sandbox. Pi has no gate beyond its extensions. Claude always runs `--permission-mode auto` (Q17) with `--permission-prompt-tool stdio`; any `can_use_tool` auto mode still raises is routed like other requests (§11). Profiles carry no permission key.

**Extensions in headless workers.** Leave pane-control and the other extensions alone; no self-disable code and no `/vibe` guard (Q12). With the owner's defaults, headless Pi showed only empty `setStatus` calls and one stderr warning (S3). `--no-extensions` plus an explicit list (106 vs 165 MiB idle) is optional memory tuning.

## 11. Dispatch

**Status: M2-04–13/15 built for Pi; original and final-delta findings are independently re-reviewed and validated; Claude directors remain M4.** Final fixes in `xtolsozm` include native base selection, correct nested-parent checkpoint inheritance, answer edges and switched-agent slash status. Actual native-tool/daemon and PTY journeys pass; current commands, evidence and limits are in STATUS. M2-14 remains owner-only. In M1 only the human dispatched (`demi dispatch`, `agents.spawn`). This ports `/vibe` semantics out of the Pi process into the daemon.

| Role | Description |
|---|---|
| Director | **One global director** (Default D): the agent you always talk to; the TUI ensures it exists and selects it on startup. It runs in `~/.local/share/demi/director/`, shared mode with no workspace, and dispatches workers with an explicit absolute `cwd` (Q39). An ordinary agent (Pi by default) with the dispatch tools and an embedded Pi system-prompt section; the owner's `APPEND_SYSTEM.md` remains in effect. When its context fills, `demi director new` replaces the session only after confirming it is idle and unattached; the old row/session remain, and children, persisted result destinations and pending request routes move atomically to the new director. Ensure/replacement is coordinated with the serialized admission gate, but the director is exempt from `max_running` (Limits below): ensure, `director new`, send-to-relaunch of a stopped or rate-limited director and attach always admit it at once and never queue it. Retiring the old director frees no worker slot, so queued workers are unchanged; a director queued by an older demid is admitted on the next drain, and replacing one cancels its old intent. The director's `shared` placement is not a workspace its children inherit: worker workspace resolution skips a director parent and falls to profile, then `[profiles.defaults] workspace`, then shared. If the registry contains multiple directors, ensure/replace refuses instead of selecting or creating another. Directors cannot be parked; explicit kill is supported. |
| Worker | Any agent started by a director, another agent or the human. Every agent has the dispatch tools and may spawn subagents up to `max_depth` 2 below the director (Default E); their results and requests go to that parent. |
| Human | Can do everything a director can, from the TUI or CLI. |

Nested in-harness subagents (Pi's `subagent`, Claude's `Task`) are **not** Demi agents: they appear as `delegate` tool items with nested children, counted in the tree, not attachable.

**Tools**, served by `demi-bridge` (a Pi extension with native tools and compact rows, preferred for Pi directors) and `demi mcp` (a stdio MCP server for Claude directors), named as in vibe mode:

The current Pi surface is `dispatch(task,name?,profile?,cwd?,workspace?,base?,model?,thinking?,tools?,mcp?,no_queue?)` (worker role fixed), `send`, `agents`, `stop`, `wait(agent_ids?,timeout_ms?)`, `result(agent_id,full?)`, `inbox(agent_ids?)`, and `answer(request_id,response)`. Tools resolve unique names/id prefixes and return compact rows. Profiles/MCP catalog and launch scoping are served; only Pi launches. The Claude MCP server remains M4.

| Tool | Args | Returns |
|---|---|---|
| `dispatch` | `task, profile?, cwd?, workspace? (isolated/shared/join:<ws>), base? (revset; implies isolated and is incompatible with shared/join), harness?, model?, thinking?, tools?, name?` | `{agent_id, workspace}` immediately |
| `send` | `agent_id, message, mode? (auto/steer/follow_up)` | disposition |
| `wait` | `agent_ids?, timeout_ms? (≤120 s)` | settled results, or nothing yet |
| `agents` | `filter?` | terse rows: status, usage, context %, workspace, diffstat, last activity, open requests |
| `result` | `agent_id, full?` | last final text (capped) plus a transcript ref |
| `stop` | `agent_id, mode (park/kill)` | — |
| `inbox` | `agent_ids?` | open requests of the director's subtree |
| `answer` | `request_id, response` | disposition (late answers refuse with `already answered`) |

**Attribution and depth (M2-04).** The director has depth 0; parentless workers have depth 1. Demid derives a worker's `parent_id` and `depth` from the caller's `hello.agentId`, ignoring any `parentId` in the spawn payload. `[limits] max_depth` defaults to 2; the daemon refuses a child whose computed depth exceeds it with `maximum dispatch depth … exceeded`. The bridge and nested CLI use the same identity, so spawning does not require registration. `agents.send` and initial dispatch tasks carry `_meta.demi.origin`: human clients are `human`, a director caller is `director`, worker callers are `agent`, and explicit `demi resume` prompts are `demi`; a resume prefix added while fulfilling an external send stays attributed to that caller. Caller-supplied attribution is ignored. The native `agents` tool prints flat compact rows with explicit parent ids, so chronological order and filtered results cannot imply a false parent from indentation.

**Interaction routing** (Q10, Q35, Default D; M2-07 built). The director is the owner's envoy. A worker's question or permission request is pushed to its **direct parent** like a result (`<agent-request id=… agent="w3">…</agent-request>`), and it remains open in the owner's inbox at the same time. The block holds the request body as plain JSON (only attributes are escaped; a literal `</agent-request` inside it is written `<\/agent-request`, the same JSON) and a final `answer with: …` line. Native `inbox` lists the caller's descendant requests and `answer` sends a structured response. The tool takes simple forms and wraps them per request kind: `answer` (the form's `answer` field; yes/no words become booleans for a confirm) or `content` for other fields, `option_id` (or an option name) for a permission, and `action` accept (default)/decline/cancel; a full `InteractionResponse` envelope in `response` passes through. `requests.respond` itself stays strict and its shape error names the envelope; the daemon enforces subtree boundaries. The owner can answer any request, including after a parent has received its copy. The daemon serializes owner and parent answers: the first accepted answer wins and late attempts get `already answered`. A parent that can't answer escalates with a normal send toward the director, guided by prompt text with no hard gate. Pending parent routes survive daemon restarts. A headless Pi parent is marked delivered only after its correlated prompt receipt; an attached route is marked delivered only after the bridge's matching custom `message_end` acknowledgment. As with results (§5), these are processing-acceptance signals, not proof of durable session append. Routes are at-least-once: after acceptance but before the persisted delivered mark, a daemon crash can reoffer the same stable request id. As with results (§5), a restart while a Pi follow-up is still queued can add another copy, which may be consumed on a later turn; a crash after consumption but before the delivered mark can also repeat it. A busy headless parent's queued route follows the result rule above (delivered only when consumed; cleared or lost follow-ups return to pending). `director new` re-pends delivered routes of still-open requests whose child moves to the new director, so the replacement is asked too.

**Results are pushed.** When a worker's turn settles, the daemon stores the final text and usage; returns it through a pending `wait` on that worker; otherwise delivers `<agent-result id="w3" status="done" turn="t2">…</agent-result>` (text capped at 16 KiB; full text via `result`) as a follow-up to a busy director or a new turn for an idle one; and notifies the human if no director listens. Delivery bookkeeping is §5 Result delivery. While the human is attached to a director, the bridge inside the interactive Pi delivers results in-process (`pi.sendMessage(…, {triggerTurn})`); without a bridge (a Claude director), results wait for the lease to return.

**Rate limits** (Q9, gap 28). A rate-limited agent is `Stopped{RateLimited}` with the reset time if known, its process parked; it resumes like an interrupted agent, never queues itself automatically, and Demi never switches harness. An explicit resume/send can wait in the capacity FIFO. For Pi, `[rate_limit].patterns` are case-insensitive substrings, defaulting to `429`, `rate limit`, `usage limit`, and `quota`; the adapter matches both an exhausted retry's `auto_retry_end{success:false}.finalError` and the settled assistant `errorMessage`. This is not a complete rate-limit classifier: Pi's retry behavior is pattern-based, some limit messages match retryable patterns, and OpenAI Codex rewrites its 429s to a ChatGPT usage-limit message that does not match Pi's transient-error patterns. Do not classify an aborted run (`agent_settled{aborted:true}`) as rate-limited; `Retry cancelled` is an abort during backoff, and aborting a retry while its request streams can report `auto_retry_end{success:true}`. Exhausted-retry failure is reported once at settle, after abort classification. The Pi adapter currently leaves `resets_at` unknown rather than interpreting human-readable durations. See REFERENCE for the exact 1.4.0 retry behavior and defaults. Claude: `rate_limit_event` with status `rejected` (shape to verify in M4). Record the real message the first time one happens naturally; never provoke one. The director gets the settled status and decides with the owner: wait and Resume, or hand the session ref or transcript path to a new agent of any harness. Cost is always shown. M2-13 implements the Pi path; Claude remains M4.

**Limits** (M2-04/10 built; Default C, Q29): `max_depth` defaults to 2; `limits.max_running` to 8; `limits.writers_per_repo` to 3. Starting, running (including idle) and attached workers count globally. The global director is exempt (owner-confirmed Q43; cross-feature review P2-B). It never counts toward `max_running`, never takes or waits for a slot, and is always admitted (ensure, `director new`, send-to-relaunch, attach). It runs shared, so it never counts toward `writers_per_repo` either. A director queued by an older demid is admitted by the next drain. An active attach lease retains its slot across the process-free handoff and headless return; attaching a dormant agent reserves capacity immediately or refuses with resume-to-queue advice. Isolated and join agents count as writers, grouped by their canonical owning jj root (including symlink aliases, subdirectories and other jj workspaces). Shared agents are assumed read-only, not restricted or sandboxed, and do not count as writers. Over either cap, dispatch queues unless `SpawnSpec.noQueue` / CLI `--no-queue` / bridge `no_queue` requests refusal. Resume and send-to-relaunch use the same serialized gate and persist any pending prompt with its origin; `resume --all` keeps its directors-first/activity order, queueing excess requests. Exit, park, kill, cancellation and launch failure drain strict FIFO; a repo-blocked head holds up later entries even when another repo could fit. Startup reconciles before draining pending intents; it never queues interrupted agents by itself. `ls` and the TUI tree show `queued`. Per-account capacity (planned default 4 per Claude account) waits for M4. Idle auto-park is separately M2-11, not part of this gate.

**Director context hygiene.** Results are capped and rows terse; a director gets a worker transcript only via `result full`. The Pi director prompt says: parallelize independent work, prefer shared read-only scouts, use explicit absolute cwd values, answer what it can and escalate the rest concisely, ignore duplicate `(worker id, turn)` results, and never merge into trunk.

## 12. TUI

**Scope (owner, Q6):** the TUI watches and lightly steers: transcripts with tool rendering, the inbox and stats. Most steering goes through a director; full interaction means attach. There is no PTY preview. Built on ratatui and crossterm with the kitty keyboard protocol. Keys are built in for now; one TOML keymap (Default N) and Demi's own theme file (Default O) are planned.

**Layout**
- **Left:** the agent tree, children nested and collapsible; indentation follows the drawn nesting, so a worker the owner dispatched is a top-level row beside the director (its dispatch depth is still 1). Secondary text and idle borders use the theme's foreground dimmed, never ANSI dark gray (near-white on some light themes). Rows show live status or activity (the selected agent's running tool), context % and cost when reported and space permits, and `?N` open questions; non-live rows show their lifecycle, so idle is never "running" (a failed agent shows `failed: <first reason line>`). Names sort naturally (`w2` before `w10`). Narrow terminals get a one-line agent switcher.
- **Right:** the focused transcript. Header: harness · model · thinking · workspace · cwd · diffstat · context, cache and cost; the director's header omits workspace, cwd and diffstat (it has no project of its own). Model and thinking are what the harness last reported via `get_state` (probed at each launch, after `agents.configure`, and on idle probes), so Pi's own defaults show when the launch chose none. A new launch forgets the previous report; until the harness answers, and for a dormant agent after a daemon restart, the launch selection shows ("—" when unset). A parked agent keeps showing what its last launch reported. The reported values are display-only: they live in demid's memory, are not persisted, and never feed inheritance (Q44 uses the persisted launch selection).
- **Bottom:** the input, `demi-editor` on `helix-core`. **Helix is the spec** (Q24); known differences are in [DIVERGENCES.md](../crates/demi-editor/DIVERGENCES.md). It starts in Insert; Esc enters Normal, where keys are Helix commands (inbox text answers use the same widget). Enter submits. Typing `/` opens a popup above the input listing the focused agent's matching commands with descriptions ("Loading slash commands…" until the catalog arrives); an exact name is listed first. ↑/↓ (or a click) choose; Enter runs the exact name, the only match or the chosen row, and otherwise asks for a choice rather than guessing (a bare `/` never runs anything); Tab completes the same way, or extends an ambiguous prefix to the matches' shared prefix. The popup works in Insert mode only and never covers the agent header. Typing a space straight after `/model` or `/thinking` opens the picker; if the draft has moved on (arguments typed) when the list arrives, no picker opens, and a command submitted while it loads runs once it arrives. Esc closes the picker and keeps the draft. Clicks never reach panes behind the inbox, help or picker. Shift+Tab cycles the focused agent's thinking level through the levels Pi lists for its model, as in Pi, via `agents.configure` (persisted like a picker choice; the draft is untouched). `0`/`$` are unbound, and `f`/`t`/`A`/`I`/`p` aren't added (Round 6 G). `handle_key` returns an `Outcome`: `Ignored` falls through to the TUI (editor bindings win), `Submit(Default|FollowUp)`, `Escape` to the host, `ExternalEditor` via the attach suspend path, `Yank(s)` copied by the host (arboard only, which can lose the clipboard on Linux without a manager; OSC 52 planned). The mode indicator and border colour show the mode.
- **Overlays:** the inbox and a modal help overlay that blocks clicks, scrolling and paste to the panes behind it; in an inbox text form `?` goes to the editor first. The TUI fetches each focused agent's live command catalog, routes Pi prompt commands, runs Demi controls and presents a model/thinking picker. Pi-screen-only actions say to attach. Busy `/compact` is refused by default: Pi's manual compact aborts the active turn without continuing it, so Demi does not queue or confirm the destructive interruption. Failed sends and controls keep the editor draft.

**Keys (outside the input)**

| Key | Action |
|---|---|
| `j`/`k` | next/previous agent (tree focused; they scroll a focused transcript); `J`/`K` next/previous agent needing input |
| `tab` | cycle tree → transcript → input (clicking a pane also focuses it) |
| `shift+tab` | cycle the focused agent's thinking level |
| `alt+↑` | take the focused agent's queued messages back into its draft; the turn continues (as Pi) |
| `↑` / `↓` in an empty input | recall messages sent to that agent this TUI session (in memory; an edited recall gives the keys back to the editor) |
| `,` / `.` | previous/next tool or thinking row; `enter` or click expands/collapses |
| `i` | focus the input; `enter` sends (`auto`), `alt+enter` as follow-up |
| `r` | inbox (`j`/`k` choose, `enter` answers, `ctrl+x` cancels) |
| `g` | jump to the director |
| `space` | leader: `a` attach, `r` inbox, `d` (points to `demi dispatch`), `s` park, `x` kill (`y` confirms; on a parked agent, marks it stopped), `R` resume, `ctrl+r` Resume all, `?` help; the status line reports each result or refusal |
| `ctrl+c` | interrupt the selected agent (§6 Interrupt) |
| `ctrl+g` | edit the input in `$EDITOR` |
| `?` / `q` | help overlay / quit from the agents pane (agents keep running) |

**Planned keys:** leader `A` attach in a kitty tab, `t` terminal and `e` `$EDITOR` in the workspace (M3); `p` profiles (M2); a second `ctrl+c` to cancel queued messages (Claude, M4); leader `w` workspace diff/forget, `c` compact, `m` model, and `gd`/`gp`/`gi`/`gw` chords (unscheduled).

**Attach gestures.** `space a` suspends the TUI (leaves the alt screen, raw mode and keyboard flags), runs the attach in the foreground, then restores and redraws. **M3:** `space A` runs `kitty @ launch --type=tab --cwd <ws> …` (needs `allow_remote_control`); kitty is the only built-in terminal (Q16), behind a small terminal strategy (open a tab or window with a command and cwd) so others can be added; `space t`/`space e` open a shell or editor in the workspace without touching the lease; editor and diff viewer are configurable commands.

**Inbox.** One list across agents, oldest first, each request a form by kind: select → list; multiselect → checkboxes; questionnaire → tabbed questions with previews; permission → allow / allow always / deny plus a note; editor → the Helix editor; form → generated from the JSON schema (simple types). M1 builds the Pi kinds (select, confirm, input, editor). Answering calls `requests.respond`.

**Notifications (M2-12).** Desktop alerts fire when a request opens, when a worker settles without a listening parent, and on a normalized error or rate-limit stop. Demid observes the existing agent event stream; settlement persistence and result delivery remain owned by their existing paths. Completion suppression shares result/request recipient eligibility: no stop intent, a live running shim or eligible parked parent (any recorded workspace must remain active), or an attached lease with a live bridge (not a releasing/resuming handoff). An unrelated director row never suppresses a worker's alert. Desktop alerts are debounced per agent and suppressed when any connected TUI reports that agent focused while visible. The TUI reports focus and visibility through connection-scoped `tui.presence`; terminal suspension for attach and `$EDITOR` marks it hidden. `notify.{desktop,bell}` controls the two channels (default true). Demid invokes `notify-rust` in a short-lived helper process with the first TUI's captured desktop environment overlaid, never mutating process-global environment; absent TUI context or notifier failure is logged once and later alerts are skipped. The terminal bell rings for newly opened requests, except for the focused agent while the TUI is visible; requests already open at startup do not ring. The Kitty OSC title is `demi (N)`, where N is the current open-request count; it is refreshed on changes and cleared on terminal restoration. Phone push is a later idea (Q13).

**Rendering.**
- `demi-render` takes normalized protocol items only (`acp.rs` maps `TranscriptEntry`s; `TranscriptView::sync` re-renders only changed entries); no wire types, I/O or terminal backend.
- **Density first (owner, Q25, Round 6 H):** about 90% of tool calls are one row, `name <state> <params…> → <summary>`; a click or `enter` expands it (edits show a highlighted unified diff, execute rows wrapped output). No blank separator rows. Thinking is a one-row expandable item in sequence with tools. User messages use a `›` marker and hanging indent. Full detail is one attach away.
- One row map serves layout and clicks (viewport `(column,row)` → item, after wrapping, scrolling and clipping; separators aren't clickable). Lines come pre-wrapped, one per screen row; item rendering is cached by `(id, revision, width, view, theme)` and rebuilt on resize.
- Markdown uses the pinned stack; fenced code uses the two-face `ansi` theme; diffs use red/green foreground gutters. Nothing sets a background or an RGB colour (a `TestBackend` test checks this; light-terminal contrast is an owner check). Compaction shows as markers. Demi wraps tool output itself. Mermaid via `merman` with `OverflowPolicy::Error` and a notice plus the source on any failure. Quality caveats: [REFERENCE › S5b](REFERENCE.md#s5b-pinned-render-crates).
- **Streaming is not tail-only:** the TUI re-renders a changed message whole. `StreamingMarkdown` (tests only so far) re-renders the full document and reports a conservative stable prefix. Image previews are later scope; S1 is the visual reference.

**Performance.** Only the focused transcript renders; other agents update only their pushed rows (a 4 Hz throttle if needed). The terminal checks input every 35 ms and redraws only on change; pushed events are coalesced into one renderer sync per loop turn (up to 4096). Idle: 0–0.2% of one core in the TUI and 0% in the daemon (target <1% each). **M1 budget** (ticket 24; release, fake Pi, quiet 4-core host, Linux only): first paint ≤150 ms cold or warm up to 1000 entries (measured 125–140 ms); streaming p95 ≤150 ms with no stall over 500 ms at ~160 deltas/s (measured p95 125–133 ms; TUI ~20%, daemon ~7% of a core; p50 grows with message length because of whole-message re-render). Budgets, not guarantees; none for macOS. Method: [PUSH-EVIDENCE](../crates/demi-tui/PUSH-EVIDENCE.md).

## 13. Roadmap and risks

Each milestone ends in something the owner can dogfood.

**M0: spikes** (done): [REFERENCE › Spike findings](REFERENCE.md#spike-findings).

**M1: Pi core, human-driven.** Built ([M1.md](M1.md)): shim, demid (registry, push, park/resume, restart reconcile, history, retention), the Pi adapter, jj create/diff/forget, the CLI, TUI v1 and the inline attach lease. No bridge and no Pi extension. Verified only against the fake harness and fake zmx on Linux; no CI (Round 7). *Exit:* the owner runs three Pi workers in three jj workspaces, closes and reopens the terminal, answers a question, attaches, and merges one by hand ([DOGFOOD.md](DOGFOOD.md)): passed on Linux 2026-10-30 (Pi 1.4.0). The real-Mac check is deferred: the owner runs it whenever they have the Mac, independent of milestones (Q42; originally scoped as Q28).

**M2: Directors** (tickets in [M2.md](M2.md); in progress). M2-01–13 and 15 are built/integrated: bridge, native tools/attribution/depth, persisted results and acknowledged push/wait, global director/replacement, profiles, serialized capacity/FIFO, rate-limit stop/manual continuation, and slash/session controls. Per-ticket reports recover independent adversarial reviews and, for all but M2-01, dedicated owner-journey reviews; M2-01's dedicated review was static-only, while later independent fake journeys exercised its Pi 1.4.0 baseline. The original M2-04 P2s and M2-13 restart P2, plus cross-feature findings for results, director capacity/workspaces, answer routing, profiles/MCP, notifications/idle park and slash controls, were fixed and independently re-reviewed. The final native-dispatch base and inherited nested-base P2s, plus answer/slash UX edges, are fixed and independently re-reviewed in `xtolsozm`. Final integrated validation passes fmt/clippy, 487 Rust tests, 12 Node tests and strict TypeScript, with real native-tool/daemon and PTY fake journeys (STATUS records evidence and limits). M2-14 owner dogfood remains outstanding. The reviewed external MCP flag is deployed on 2026-11-01: `~/code/pi-extensions` local `master` at `uprqvysv`, the checkout Pi loads (not pushed). *Exit:* the director workflow runs entirely through Demi and the owner adopts it (`/vibe` let go, 2026-11-03; M2-16/17 extension UI and queue built after the run). The real-Mac check (Q42) is independent of M2 and remains owner-deferred.

**M3: Review.** Stale handling, hunk integration, kitty shortcuts, terminal and editor in the workspace, and `@` file completion in the input: typing `@` offers paths under the focused agent's cwd, fuzzy-matched by an existing Rust crate (directory walking that respects ignore files, plus a fuzzy matcher) so it is fast and small to build; it accepts `~` and `..` and inserts the path text, which Pi reads as usual.

**Backlog (unscheduled; owner to decide):** name jj workspaces after the agent as well as its id, since `demi-<ulid>@` in `jj log` doesn't say which agent it is (Linux dogfood, 2026-10-30).

**M4: Claude Code.** The Claude adapter (codec, driver, fixtures in `fixtures/claude/`), the permission and questionnaire inbox, `demi mcp` for Claude directors, the rate-limit meter, mixed-harness dispatch.

**M5: Remote hosts** (Q18, right after M4). Each machine keeps its own daemon and state; the local TUI and CLI reach a remote `demid` over SSH; `AgentRow` gains `host`. Design to be written before M5.

**Later.** The ACP adapter, once the owner uses an ACP agent (Q20); transcript search, budgets, images, Mermaid polish; conflict surfacing and git-only repos (moved out of M3 by the owner, 2026-11-03). Never adopting sessions Demi didn't start (Q19).

| Risk | Signal | Fallback |
|---|---|---|
| `tui-markdown` falls short | dogfooding vs S5b snapshots | replace it with an own pulldown-cmark renderer (~1.9k lines); never two, never vendor |
| `helix-core` git dependency (unversioned API, rare releases) | a tag bump breaks the build | stay pinned; if it breaks irrecoverably, reimplement the needed motions (~1k lines) rather than vendor |
| Harness protocol drift | fixture tests fail on a bump | `#[serde(other)]` / untagged fallbacks; `raw` events |
| Memory per idle harness (§1) | `daemon.status` RSS (planned) | parking; cap `max_running`; `--no-extensions` list for Pi workers |
| A systemd unit stop kills agents (S2c) | agents go `interrupted` with the terminal | accepted (Q23); documented; sleep/wake unverified |
| Claude headless differs from its docs | gap 17 items | degrade capabilities (no questionnaires → plain permission) |
| Handoff feels clunky | dogfooding | a PTY preview (tui-term + vt100), or keep the agent attached until it exits |
| jj churn with many writers | dogfooding | shared mode for read-only work; owner merges |
| Shared Claude rate limits | `rate_limit_event` | stop as rate-limited (Q9); per-account `max_running`; manual handoff |
| Fake-harness fidelity: every test uses the fake Pi and a Python fake zmx | dogfood behaves differently | fix the fake from the observation; new fixtures only with owner authorization |
| macOS untested: no full cross-check from Linux (`tree-house` C build), no CI | the real-Mac check fails | fix on the Mac; it is the only macOS evidence |

## 14. Gaps

Open:

| # | Gap | Why it matters | Plan | Blocks |
|---|---|---|---|---|
| 8 | Survival across systemd unit teardown (S2c); sleep/wake and in-flight requests untested | agents can become `interrupted` on some Linux setups | risk accepted, no Linux-only wrapper (Q23); sleep/wake skipped in the Linux dogfood (2026-10-30), left to the real-Mac check step 3 | the deferred real-Mac check / owner (Q42) |
| 13 | **Bridge delivery while attached.** M2-03/04 install the content-addressed bridge and bind identity; M2-05 pushes results and acknowledges matching custom message acceptance | at-least-once duplicates; real-Pi tools/delivery remain unverified | Fake lease/socket and mocked Pi acceptance tests cover claim/ack, disconnect and restart. M2-08 only reads owner profile/prompt files; plain Pi is untouched | M2-05 / owner live check |
| 17 | **Claude headless residuals** (most verified in S4): `elicitation`, `request_user_dialog`, multi-select AskUserQuestion, auto-compaction, `rate_limit_event` warning/rejected states, `--fork-session`, `stop_task`, hooks via `initialize`, leaf choice on resume, whether `now` hard-aborts unbackgroundable tools, `get_usage` stability | capabilities and hydration edge cases | **pre-authorized** live fixture recording on S4 terms (Haiku, low effort, subscription, disposable `/tmp` repos, scrubbed, owner checks before commit, about $0.10); rate-limit states only if natural | M4 |
| 20 | **Claude autonomous turns:** background completions start turns Demi didn't send | status, delivery and inbox can't assume a Demi send per turn | ordinary turns in codec and driver (§6); test with `stream-now-backgrounds-bash`; attach decided (§8) | M4 |
| 23 | **macOS on real hardware:** launchd reparenting on terminal-app quit, notify-rust's ObjC half and bundle id, zmx, kitty remote control, `periodic` tmp cleaning of live sockets | macOS is first-class | the guided real-Mac check, last, before M1 exit (Q28); remind the owner | the deferred real-Mac check (Q42) |
| 25 | **zmx residual:** kitty graphics after reattach (closing the terminal while attached and `demi attach-exec`'s exit receipt under real zmx passed the Linux dogfood, 2026-10-30) | attach polish | try it when an agent outputs images | the deferred real-Mac check / owner (Q42) |

Closed (number → where it is settled): 1 registry (§5); 2 Pi session ref (§4 Spawn); 3 session drift while attached: out of scope (§8; Claude revisits in M4); 4 zmx contract (§8); 5 retention vs hydration (§5); 6 snapshot-then-subscribe (§5); 7 start race and version skew (§5); 9 config and paths (§4, §5); 10 Pi RPC behaviours (§6, REFERENCE); 11 testing strategy (§6 Testing); 12 `wait` vs push (§5 Result delivery); 14 `--mcp` flag (§10); 15 extension exclusion (§10); 16 notifications without a desktop (§12); 18 attach without a TUI (§8, Q20); 19 idle cache warming: not applicable by default (§4 Park, REFERENCE); 21 Claude trust on attach (§8, Q30/Q34; concurrent-write check in M4); 22 Claude config inheritance (§10, Q31); 24 C build dependencies: accepted (a C compiler for `helix-core`'s `tree-house`; Xcode CLT on macOS), `fancy` highlighting, grammars pre-warmed off the UI thread, exclusions listed in `crates/demi-tui/README.md`; 26 vendored Codex upkeep: moot; 28 Pi rate-limit detection is built by M2-13 (§11; documented string-classifier limits, reset unknown); 29 MCP `inherit` (§10; cross-repo hash check in M2); 30 nested-dispatch base (§9); 27 Pi orphan tool call after a crash mid-dialog: resume re-asked the question and finished (Linux dogfood, 2026-10-30).
