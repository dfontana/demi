# Demi design

The single implementation design. Verified external facts and evidence: [REFERENCE.md](REFERENCE.md). Owner decisions still pending: [OPEN-QUESTIONS.md](OPEN-QUESTIONS.md), cited here by topic. Progress: [STATUS.md](../STATUS.md).

1 Decision · 2 Product · 3 Architecture · 4 Process model · 5 Daemon API · 6 Adapters · 7 Normalized vocabulary · 8 Attach · 9 Workspaces · 10 Profiles and capabilities · 11 Dispatch · 12 TUI · 13 Roadmap and risks · 14 Gaps and required research

## 1. Decision (ADR-0006)

**Status:** Rust/dispatcher direction confirmed by the owner 2026-10-23; detailed design remains a proposal except for explicit chat decisions and the Defaults review (2026-10-24) recorded in [OPEN-QUESTIONS.md](OPEN-QUESTIONS.md). Sections carry "M1 as built" notes where the code differs, and "Under review" notes for questions the M1 design audit ([docs/audit-m1/](audit-m1/)) raised for the owner. Proposed 2026-10-22. It supersedes ADR-0001 to ADR-0005, which have been removed from the tree. The last revision that contains them is jj change `wzoqpvnp` (commit `9131f834`).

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
| Persistence | daemon + shims; survives UI and daemon restarts; park/resume | idle auto-park | — (no adopting sessions Demi didn't start, Q19) |
| Dispatch | `demi dispatch` CLI, human-driven | directors via `demi-bridge` / `demi mcp`; result push; `wait`; limits and queues | budgets |
| Workspaces | jj create, diff, forget; shared mode; settled diffstat; frozen-parent nested dispatch | git-only repos: offer jj, else git worktree (Q15); stale handling (M3) | per-repo build-cache policy |
| Visibility | tree, live transcript, context/cache/cost | subagent counts, widgets, status lines, rate-limit meter | transcript search |
| Interaction | inbox: select/confirm/input/editor | director-first routing and inbox tools (Q10); Claude permissions and questionnaires; notifications | |
| Control | send (steer/follow-up), interrupt, stop | compact, model/thinking, slash commands | — |
| Attach | inline handoff via zmx | kitty tab; terminal/editor in workspace (M3) | — |
| Capabilities | — | profiles from `~/.pi/agent/agents/*.md` and MCP scoping (M2, §13) | skill scoping |
| Editing | helix-mode input | helix navigation in tree/transcript | — |
| Hosts | local | remote hosts over SSH right after M4 (Q18, M5) | — |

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
| `demi-adapters` | `pi/`, `claude/` (`codec.rs` pure, `driver.rs`), `acp/` later; the tool classification table | protocol |
| `demi-fake` | test-only scripted harness (`demi-fake-pi`) speaking Pi RPC from JSONL (Claude later); its tests decode every record through the Pi codec | protocol (adapters in tests) |
| `demi-it` | test-only: a `demi-it` multicall binary (`shim`, `fake-pi`, `daemon`) standing in for `demi`, and the daemon, CLI, attach and PTY end-to-end tests | demi, fake |
| `demi-daemon` | registry, router, lease, limits, result delivery, notifications, workspaces | protocol, adapters, shim (only for `private_dir`) |
| `demi-render` | items → ratatui lines: pinned markdown/highlight/diff crates (S5b) + own glue: dense one-line tool rows, expand/collapse with hit-testing, diff view, `StreamingMarkdown` (full-document rendering with a conservative stable prefix; M1 as built: used only by tests, the TUI re-renders whole messages), Mermaid via pinned `merman` (source fallback). No vendored code, no tokio or crossterm. | protocol |
| `demi-editor` | Helix-behaviour input widget: `helix-core` (pinned git tag `25.07.1`; it isn't published on crates.io) for buffer, selection, transaction, undo and motions; own keymap, mode machine, labels, soft wrap and widget. Helix types never leave its API. | — |
| `demi-tui` | app: tree, transcript, inbox, overlays, attach gestures | protocol, render, editor |
| `demi` | multicall binary: TUI, CLI, `daemon`, `shim`, `mcp` (rmcp) | all |
| `bridge/` (TS) | Pi package `demi-bridge`; types generated from protocol JSON Schema | Pi extension API |
| `fixtures/` | recorded harness sessions `fixtures/<harness>/<scenario>.jsonl` | — |

**Rules**
- Only `demi-adapters` knows harness wire formats. Render and TUI code see only `demi-protocol` types; the `demi-render` public input is normalized protocol data only. No crate depends on a model-provider SDK. M1 as built (ticket 14): `demi-daemon` drives harnesses only through `demi_adapters::driver::{Harness, Driver}` (§6); the Pi argv, bridge install, command names, idle and receipt gating, hydration and drift settlement live in `demi_adapters::pi` (`PiHarness`, `PiDriver`). The daemon still picks Pi as its only harness and advertises the `attach.pi.zmx` capability.
- Decode harness protocols tolerantly: unknown records become `raw` events and never crash anything. Every harness version bump reruns the codec fixture tests. Untested versions are never refused. There is no version warning (owner, Round 7: dropped).
- Harness session files are the truth, and Demi never edits them. The registry is rebuildable metadata.
- One writer per session, enforced by the attach lease. No automatic replay or resume.
- Persist intent before external work: the agent row before the shim spawn, the workspace row before `jj workspace add`. Reconcile on daemon start. That is the full extent of the durability machinery.
  M1 as built, it is not: each of these fixed a real review finding, and logs are still the truth with no ledger, but the code also has replay from seq 1, `t` tick records, replay gating, reconnect logic, a persisted stop intent, answer tagging, prompt-receipt barriers, five persisted lease states with restart recovery, and logged-hydration replay. Writer exclusivity is one flock: `shim.lock`, held by the RPC shim or by the `demi attach-exec` helper (§8; ticket 18 replaced the mkdir/PID fence and `sh` wrapper). *Under review (M1 audit, 2026-10-25):* whether new crash-window machinery needs an observed failure first; see [docs/audit-m1/](audit-m1/) (audits 1, 2 and 5).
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
| Draining | Always read stdout (LF-only `read_capped`, which holds at most 8 MiB + 1 byte of a line; ticket 22), even with no client connected; Pi stalls on backpressure. The log file is the buffer; never backpressure the child. Clients copy record-aligned byte ranges straight from the file, so catch-up and live follow share one code path. stdin writes go through one writer task, so evicting a client mid-write can't tear a line. |
| Log | One log per launch, `events.<launch>.log`, in the format `<seq>\t<raw line>\n`, LF-only framing, seq from 1. On restart, rebuild a sparse offset index (every 256th record) and truncate a torn tail; a failed append truncates its partial bytes. No fsync: a host crash loses the tail, which means a lost turn, not corrupt state. **Both directions, timed (ticket 06a):** every stdin line the shim writes is logged too, just before it is written to the pipe, and every record carries its receive time: `<seq>\t<o|i|t>\t<unix ms>\t<line>`. A `tick` request appends an empty `t` record, a time mark, so time can pass in the log without harness output (dialog deadlines below). A stdout line over 8 MiB is never buffered whole: it becomes an `x` record, `<bytes>\t<first 1 KiB>` (§6 Pi driver requirements; ticket 22). One ordered, timed log holds both directions (see Daemon restart and §5 Snapshot then subscribe); a `write` reply returns its input record's seq. |
| Socket | One path: `<runtime>/s/<agent-id>.sock`, mode 0600 in a 0700 owner-checked directory. One 103-byte limit on both OSes (sun_path is 104 on macOS); longer paths fail closed. Peer uid via tokio `UnixStream::peer_cred()`, which hides `SO_PEERCRED` vs `getpeereid` (no cfg in Demi code). |
| Protocol | LF-delimited JSON requests: `read{from}`, `write{line}` (rejected if it contains LF), `signal{sig, group?}`, `status` (includes the shim version), `close_stdin`, `ack_exit`. Output is multiplexed: log records start with a digit, while JSON replies and `{"event":"exit",…}` start with `{`. Exit is sent only after the client has caught up to the final seq. `signal{group:true}` stays valid after the child exits (the pgid can't be reused while members live; once the whole group has exited it could be, a known and accepted residual); a single-pid signal is refused after exit. |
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
  bridge-v1/index.ts                                    installed session-trace hook (§8)
  agents/<agent-id>/
    shim.lock
    shim.sock  shim.log                                 M1 as built: a second, unused shim socket and the shim's diagnostics
    events.<n>.log  stderr.<n>.log  exit.<n>.json       per launch n
    launch.<n>.json                                     argv, env keys (no secret values), cwd
    attach.<lease>.exit  session-trace.<lease>.jsonl    per attach lease (§8)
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

  M1 as built: there is no `LaunchPlan` type; the harness returns the argv (`Harness::argv`, which also installs the bridge and creates the session dir), and the daemon adds Demi's identity env (§5 env). There is no `get_state` handshake (step 5). Spawn is asynchronous: a workspace or launch failure leaves the agent `failed` after `demi dispatch` has already printed success; `demi ls` prints the reason beneath the table, `demi ls --json` includes it in the row, and it is logged in `demid.log`. The client that starts the daemon passes its environment and cwd to every later shim and harness, as tmux does.

  A Pi session file doesn't exist until the first prompt's user message completes, so park, hydrate and attach treat a missing file as an empty transcript.
- **Daemon restart:**
  - For each live shim (lock held), reconnect and replay **the current launch's log from seq 1** through a fresh codec, emitting nothing up to the persisted `last_seq`, then go live. The codec is a reducer: open dialogs, open tool calls, message ids and the held assistant error exist only in its state, so replaying from `last_seq + 1` alone would lose them (design review, 2026-10-24; S2b replays 182 MiB in 1.2 s, so this is cheap). Replay is at-least-once, so consumers dedupe by cursor, and `last_seq` is persisted after processing.
  - Answers, cancels and interrupts that demid wrote to stdin are part of that history: Pi has no "dialog closed" event, so an answered dialog is known only from the stdin side. The shim logs stdin lines in the same ordered log (§4 Log), and the codec decodes both directions. This keeps one total order (an answer racing a Pi dialog timeout, say) without a second store.
  - For each dead shim, mark the agent `exited` (a clean exit file) or `interrupted` (a non-zero exit, a signal, or no exit file), with the reason.
  - Nothing is resumed automatically.
  - Ticket 15: finished agents are dormant metadata, with no actor, transcript, ring or replay task on startup. Only a live shim's latest launch is replayed (plus actors needed to recover active attach leases). Commands create a dormant agent's actor lazily; transcript reads do not. Finished launch data is released on exit. Startup still enumerates agent metadata and looks up each latest launch, but never reads finished event logs. A deterministic test seeds finished launches and asserts zero actors/background replay owners; its harness panics on any replay attempt.
  - A failed connect to a live shim on restore still marks the agent `failed`, and `lost()` stops retrying after 5 s, leaving it `running`; these lifecycle limits are separate from history.
- **Resume** (per agent, or **Resume all** from the TUI/CLI). Applies to `interrupted` agents (host sleep/reboot/logout, shim or harness crash):
  1. Relaunch the harness headless on the agent's `SessionRef` (Pi `--session <file>`, Claude `--resume <id>`). Respect `maxRunning`, queueing the rest. Directors first, then workers by last activity.
  2. If the agent was **mid-turn** when interrupted (last status thinking/tool/compacting/retrying), send a resume message with `origin: demi`. Default text (configurable): *"Demi: your previous turn was interrupted ({reason}, {time}); this was not a rejection of your last action. Re-check the current state (files, workspace, running processes) before repeating any side effect, then continue the task."* (After an interrupt, Claude treats the cut-off tool call as a user rejection and won't retry it unprompted, S4. A Pi session closed with a dialog pending ends in a tool call with no result; Pi reopens it, S3.)
  3. If it was **idle**, only relaunch. If it was **waiting on a request**, that request can't be restored (the harness dialog died with the process), so mark it `expired` and send the resume message, which makes the agent ask again if it still needs to.
  4. Never resume automatically. Never replay a recorded command.

  M1 as built (ticket 18): an unrequested exit with code 0 is `exited`. A non-zero exit or a signal, at any status, is `Interrupted{reason}`: the exit code or signal, then up to 20 non-empty lines from the last 16 KiB of `stderr.<n>.log`; a shim that died without an exit record says so. `demi ls` prints each reason under the table and the TUI tree row shows its first line. Only an agent cut off mid-turn gets the resume message, whose `{reason}` is "its process ended: <first line>". `send` to an `interrupted` mid-turn agent relaunches it and puts the resume message ahead of the text in the same prompt, so `send` and `resume` never differ. A bare `resume` of an agent that was idle leaves it `idle`. Ticket 21: **Resume all** is `demi resume --all` and TUI `space ctrl+r`; both resume each `interrupted` agent through `agents.resume` (directors first, then by most recent activity; no `maxRunning` queue yet), continue past a refusal and report it. The TUI parks (`space s`), kills after a `y` confirmation (`space x`) and resumes (`space R`) with the same RPCs. The resume text isn't configurable. `send` still relaunches `stopped` (killed) and `failed` agents. `stop` on an agent that isn't running normally changes nothing; `stop --kill` on a parked agent marks it `Stopped{User}`. The CLI prints the agent's actual state.
- **Shim killed, child alive:** the child gets EOF on stdin and shuts down, leaving no exit file. The agent becomes `interrupted` and is never respawned automatically.
- **Park:**
  1. settle, or interrupt;
  2. cancel open requests (Pi: `extension_ui_response{id, cancelled:true}` per open dialog, the only cancel Pi has; Claude: `interrupt` makes the CLI send `control_cancel_request`);
  3. close stdin;
  4. the shim reaps the child;
  5. the agent becomes `parked` and keeps its `SessionRef`.

  The next `send` relaunches it. Parking is for memory only (idle RSS: Pi about 165 MiB, Claude about 255 MiB). Pi doesn't warm the cache while idle by default (S3), so cache spend is no reason to park. Idle workers park after 20 minutes; directors never auto-park (Q29).
- **Failure semantics:** a crash mid-turn is lost work, not corrupt state. Explicit `resume`, or `send` with a new message, relaunches with the resume context above. There is no effect ledger and no exactly-once machinery: tool side effects are the harness's business.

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
agents.send(id, text, images?, mode: auto|steer|follow_up = auto, origin: human|director) -> {disposition}
agents.interrupt(id, cancel_queued?)        agents.stop(id, mode: park|kill)      agents.resume(id)
agents.remove(id, workspace: keep|forget)   agents.compact(id, instructions?)     agents.commands(id) -> [Command]
agents.configure(id, model?, thinking?, mcp?: [name])
transcript.get(id, before?: ItemId, limit?) -> [TranscriptItem]
events.subscribe(ids: [id] | all, kinds?) -> {subscription_id}
   notifications: event{agent_id, seq, event: AgentEvent}, row{AgentRow}
events.unsubscribe(subscription_id)
requests.list(agent_id?) -> [InteractionRequest]        requests.respond(request_id, InteractionResponse)
attach.begin(id, if_busy: wait|interrupt) -> {argv, cwd, env, zmx_session}         attach.status(id) -> LeaseState
workspaces.list(repo?)   workspaces.diff(agent_id) -> String   workspaces.forget(agent_id, delete_dir: bool)
profiles.list() -> [Profile]                mcp.catalog(cwd) -> [{name, transport, source}]
```

`mode: auto` means `steer` when the agent is busy and a new turn when it is idle.

**M1 as built.** Parameter and result types are in `demi_protocol::daemon`; the sketch above is the target. Served:
```
hello(client, protocol_version) -> DaemonInfo
daemon.status() -> {agents, running, pid, uptimeMs}      // no shims, no rss
daemon.shutdown()                                        // no park; the daemon exits, shims keep running
agents.list() -> [AgentRow]   agents.get(id) -> {row, requests}
agents.spawn(SpawnSpec) -> {id, name}
agents.send(id, text, mode) -> {disposition}             // no images, no origin
agents.interrupt(id) -> {cleared: [text]}               // no cancel_queued; the cleared queue is returned (§6)
agents.stop(id, mode: park|kill)   agents.resume(id)
transcript.get(id, before?: {launch, index}, limit?) -> {entries, cursor?, before, unavailableLaunches}
agents.remove(id, workspace: keep|forget = keep) -> {workspaceId, workspaceForgotten}
events.subscribe(ids?, since: {id: cursor}) -> {}        // event, row, row_removed, resync, lagged notifications; no unsubscribe
requests.list(agent_id?)   requests.respond(request_id, response)
attach.begin(id, force) -> {leaseId, argv, cwd, env, unsetEnv, zmxSession}
attach.end(id, leaseId) -> status          attach.status(id) -> {leaseId, state, zmxSession, startedAt, notice?} | null
attach.release(id) -> status               // escape hatch: refused while shim.lock or the zmx session is live
```
Not served: `agents.compact/commands/configure`, `workspaces.list`, `profiles.list`, `mcp.catalog`. `workspaces.diff` / `forget` operate on an agent's workspace. Diff snapshots that workspace; forget refuses while agents still use it and preserves the directory unless `delete_dir` is true. A spawn that sets `SpawnSpec.profile`, `.mcp` or `.limits` is rejected with an error naming the field (M2 scope, ticket 23); `harness` must be Pi. A spawn with no `workspace` runs `shared` in its `cwd`; the CLI asks for `isolated` only with `--isolated`. The config file currently supports only `logs.retention_days`; environment overrides: `DEMI_PI_COMMAND`, `DEMI_SHIM_COMMAND` and `DEMI_ZMX_COMMAND` (JSON argv arrays), `DEMI_BRIDGE_PATH` (absolute hook file), `DEMI_RUNTIME_DIR` and `DEMI_RPC_TIMEOUT_MS` (client deadline, default 30 s).

The authoritative shapes are the Rust types in `demi-protocol` (`agent.rs`) and the generated `schema/demi-protocol.schema.json`; the sketch below mirrors them.

```rust
struct SpawnSpec {
    task: Option<String>,                 // None = idle agent (e.g. a director)
    name: Option<String>, role: Role,     // Director | Worker
    parent_id: Option<AgentId>,           // filled by bridge/mcp from DEMI_AGENT_ID
    profile: Option<String>, harness: Option<HarnessId>, model: Option<String>, thinking: Option<String>,
    cwd: PathBuf,
    workspace: Option<WorkspaceReq>,      // Isolated{base} | Shared | Join{workspace_id}
    mcp: Option<McpSel>,                  // Names(Vec) | Inherit | None; resolved to names by demid (§10)
    env: BTreeMap<String, String>,        // non-secret extras
    limits: Option<Limits>,               // max_turns, budget_usd
}   // no permission mode: Claude always runs `auto` (Q17)
struct AgentRow {
    id, name, role, parent_id: Option<AgentId>, depth: u8, harness: HarnessId, model: Option<String>,
    cwd, workspace_id: Option<WorkspaceId>,   // a `host` field for SSH is added when remote hosts land
    lifecycle: Lifecycle,     // Queued|Starting|Running|Parked|Stopped{RateLimited{resets_at?}|User}|Attached|Exited|Interrupted{reason?}|Failed{message}
    status: RunStatus,        // live, from events (§7)
    usage: Option<UsageSnapshot>, open_requests: u32, subagents_running: u32,
    last_activity: Option<LastActivity{at, summary}>, diffstat: Option<Diffstat{files, added, removed}>,
}
```

**Agent environment** (headless and attached launches alike):
- `DEMI_AGENT_ID`;
- `DEMI_PARENT_ID`, if there is a parent;
- `DEMI_DEPTH`;
- `DEMI_SOCKET`;
- `DEMI_HEADLESS=1`, on headless launches only (read only by Demi's own `demi-bridge`; the owner's other extensions get no Demi-specific code, Q12);
- `DEMI_SESSION_TRACE=<agentDir>/session-trace.<lease>.jsonl`, on attached Pi launches only (§8).

M1 as built: launches also set `DEMI_RUNTIME_DIR` and `DEMI_SESSION_TRACE_OWNER` (the bridge's PID marker, reset to empty by every launch plan). `DEMI_PARENT_ID`, `DEMI_HEADLESS`, `DEMI_SESSION_TRACE` and `DEMI_SESSION_TRACE_OWNER` are set to empty strings rather than left absent when they don't apply, so values inherited from the daemon's environment can't leak.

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

M1 as built (`demi-daemon/src/registry.rs`, `meta.schema_version` 1): `agents` has no `profile`, `thinking`, `host` or `mcp` columns and adds `usage` (latest snapshot) and `stop_intent`; `launches` stores `child_pid`, not `child_pgid`; `workspaces` has `base`, `base_commit` and `colocated`, with no `mode` or `git_branch`; `workspace_stats` stores settled diffstats, and `owned` becomes true only after `jj workspace add` succeeds and is checked before any forget; `requests` keeps one `payload` with no `kind`; `attach_leases(lease_id, agent_id, payload JSON)` keeps every attach interval. There are no `deliveries` or `usage` tables.

**Config.** `$XDG_CONFIG_HOME/demi/config.toml` (default `~/.config/demi/config.toml`). State, data and runtime paths follow the XDG variables on **both** OSes (`~/.local/state/demi`, `~/.local/share/demi`), not `~/Library`, so there's one convention and no OS branch. Keys: `limits.{max_running, per_account, writers_per_repo, max_depth}`, `park.idle_minutes`, `rate_limit.patterns` (§11), `workspaces.root`, `workspaces.default_base` (`trunk()`), `resume.message`, `logs.retention_days` (30), `keymap.*`, `theme`, `notify.{desktop, bell}`, `harness.<id>.{command, extra_args}`. Profiles stay in `~/.pi/agent/agents/*.md`. Ticket 15 implements `logs.retention_days` only; other keys remain unimplemented. Missing config/keys use 30 days; malformed TOML or a negative/non-integer retention value refuses daemon startup. Changes take effect on daemon restart; see the environment overrides above.

**History and paging (ticket 15).** `transcript.get` returns the latest 200 reduced entries by default (`limit` 1–1000), in chronological order. `before` in the result is an exclusive `{launch,index}` boundary to pass for the preceding page; null means exhausted. `index` addresses the launch's coalesced display entries, not raw events. Paging merges whole messages/tool updates, never cuts a streamed chunk, and never executes logged input. `cursor` remains the latest replayed event boundary, independent of the selected page, for snapshot-then-subscribe. A live launch is served from its actor's in-memory transcript (the same reducer, up to its processed seq) and its log is never decoded; only finished launches are reduced from disk. Missing/pruned logs encountered while finding a page are listed in `unavailableLaunches`; there is no automatic session-file fallback yet. Positions remain valid while entries append; hydration only appends (ticket 23).

Finished-launch replay runs on blocking workers, uses only generic `Driver` outputs, and has no historical cache or registry side effects. It streams log records, reduces one launch at a time and retains only the selected page between launches. **Limit:** the query-time working set/CPU can still grow with the size of one launch (and a driver's hydration snapshot), not only the page size; there is no persistent entry index/checkpoint. An `Output::Hydrated` read always appends to its launch, just as in the live actor, so earlier launches stay pageable: a full read (a session switched while attached, or nothing saved) appends a "new session" notice and then the whole session (ticket 23). `demi show` pages to the start and names expired launches. The TUI starts with the newest page and prepends preceding pages when scrolled above the top; missing launch logs are named in its status line. Focus changes and reconnects reset to the newest page.

**Log retention.** An asynchronous sweep runs at startup and hourly. For finished agents, `logs.retention_days` (default 30; 0 means the next sweep) prunes each launch's `events`, `stderr`, `exit` and `launch` files. Age uses the shim exit receipt's Unix **seconds**, converted to milliseconds; failed/interrupted launches without that timestamp use the agent's last metadata update. Any live shim or active attach lease protects the agent's logs. Running/starting/queued/attached rows are not retention candidates. Registry rows/names remain until removal; unknown files, attach traces, directories and shim locks are not pruned. Harness session files are never deleted.

**Removal.** `agents.remove` refuses any live shim (or held `shim.lock`), active attach lease, or starting/running/attached/queued agent. Default `workspace:keep` leaves workspace metadata and files intact; the CLI then prints the kept path and suggests `jj workspace forget demi-<id>` (and `demi forget` before removing next time) unless the workspace is already forgotten. Explicit `forget` is the same forget as `workspaces.forget` with `delete_dir` (`Daemon::forget_workspace`): it snapshots first, deletes only an owned directory under Demi's workspace root, handles a directory already deleted by hand, deletes the leftover directory of an already-forgotten workspace, and refuses while another agent uses that workspace. The owner checks/merges changes before choosing it. Removal prunes the known launch artifacts and deletes that agent's registry requests/leases/launches/row, freeing its name for an explicit new dispatch. Automatically allocated `w<n>` names still advance monotonically. It never deletes harness sessions or unknown directories. CLI: `demi remove <agent> [--forget-workspace]`.

**Snapshot then subscribe.** Every event carries `agent_id` and a cursor `(launch, seq, idx)`: one log record can decode to several events (a Pi `message_end` closes a message and updates status), so `idx` numbers the events within the record. Events demid makes itself, not from a log record, can't take a log seq; with stdin logged by the shim (§4 Log) almost none remain. The one known case was a Pi dialog's `timeout` (§7), which Pi resolves silently. It now has a place in the log: a dialog expires at the first record stamped at or after its deadline, and when no record comes, demid asks the shim for a `tick`. Live and replay therefore expire it at the same record (review fix, ticket 06c). Timers and commands wait until a restarted daemon's replay has caught up. `transcript.get` returns `{entries, cursor, before, unavailableLaunches}`, and `events.subscribe(ids, since: {id: cursor})` replays from that cursor out of demid's bounded per-agent ring (last 10k events), falling back to the shim log. Clients dedupe by cursor. After a daemon restart, clients reconnect and resubscribe from their last cursor.

**M1 as built (ticket 16).** The ring tracks its coverage boundary, not just its first entry. An older cursor replays retained launch logs on a blocking worker, through the same harness driver and deterministic event indexing as live decode; it never executes logged input. A subscription registers with the live broadcast before replying, replays after each supplied cursor, then deduplicates buffered/live events against the last sent cursor. An unavailable log produces `resync{id}` instead of a silent gap; a bounded outbox/broadcast overflow produces `lagged` and ends that subscription. Replay from disk backpressures rather than overflowing the outbox. `row` updates the tree, `row_removed{id}` removes a row, and interaction events update the inbox. Synthetic tool/request closes on exit (including an unrequested crash) reach subscribers and reproduce the same cursors on later log replay. A logged hydration emits `AgentEvent::Hydrated` as the first event in its record, telling the client to refresh its display page. `Output::QueueCleared` only completes the interrupt RPC; it consumes no event index in either live decode or history replay. A final record with no events still anchors any synthetic closes. The integrated ticket 16/18 API used protocol version 2, including the interrupt result and interrupted lifecycle reason; ticket 23 made it 3 (`Hydrated` lost its `reset` field).

The TUI opens a subscription before its initial lists/page, then makes no periodic snapshot calls. It buffers notifications until the row/inbox snapshot is installed and buffers transcript events during page hydration, discarding cursors already represented by the page. It hydrates once per focus or connection, resumes the subscription with its last focused cursor on reconnect, and refreshes the page on `resync` or a hydration marker; `lagged` resubscribes immediately. A newer resync invalidates an in-flight page. Other agents' transcripts are not retained by the UI; selecting one fetches its latest page. Transport/hydration stays on a host worker and push reads on a separate bounded reader, never on the terminal thread. The UI draws only changed state. Bounded release idle measurements on 2/200/400 loaded entries are in [PUSH-EVIDENCE](../crates/demi-tui/PUSH-EVIDENCE.md); they replace the audit's polling cost, not its unmeasured first-paint/streaming budgets.

**Start race and version skew.**
- A client connects to `<runtime>/demid.sock`. If that fails, it takes `flock(<runtime>/start.lock)`, re-checks, then spawns `demi daemon` (which `setsid`s itself, logging to `<state>/demid.log`) and waits for the socket. The daemon holds a separate `demid.lock` for its whole life, so a second daemon fails at once; the start lock only serializes clients. (The design first had one lock for both, which can't work: the client would hold the lock the daemon needs.) A stale socket is unlinked only by the daemon holding `demid.lock`. `daemon.shutdown` is accepted before `hello`, so `demi daemon restart` works across protocol versions.
- `hello` compares `protocol_version`. On a mismatch the client exits, offering `demi daemon restart`, which parks nothing: shims survive and the new daemon reconnects. A shim reports its own version in `status`; a protocol-incompatible shim is left to finish, and its agent is relaunched on the next park. Owner, Round 7: no shim version check is planned (the daemon never sends `status`); after a log-format change, unparsable lines are skipped silently.

**Result delivery** (`deliveries` table, at-least-once).
- A settled worker turn inserts one `pending` row. That includes autonomous Claude turns that Demi didn't start (a background Bash or Agent finishing, §6). A pending `wait` that covers the worker returns it and marks it `claimed`.
- Otherwise demid delivers pending rows to an idle director as **one batched message** (`<agent-result>` blocks in turn order), or as a single `follow_up` when the director is busy. Rows are marked `delivered` after the harness accepts the message.
- A crash between accept and mark can deliver twice. Each block carries `id` and `turn`, and the director prompt says to ignore repeats.
- When the director is attached, a live bridge (`hello{client:"bridge", agent_id}`) receives `deliveries.claim` pushes. Without a live bridge, rows wait for the lease to return.

**Notifications.** The TUI does the bell and the kitty title badge. demid sends desktop notifications through `notify-rust` using the environment captured from the first TUI client's `hello` (`DISPLAY`/`WAYLAND_DISPLAY`/`DBUS_SESSION_BUS_ADDRESS` on Linux; macOS needs none). If there's no desktop session, it skips desktop notifications silently and logs it once. M1 as built: the TUI rings BEL for new questions (§12); no title badge or desktop notifications.

## 6. Adapters

An adapter is a pure codec plus a small driver, so almost everything can be tested from fixtures with no processes running. The codec never touches a process: the driver (demid's per-agent task) writes its lines to the shim and feeds the shim's records back in. Handshakes and stats polls are therefore ordinary commands (`GetState`, `GetStats`) whose replies come back through `decode` as correlated responses, not async calls on the child's stdio.

```rust
enum HarnessId { Pi, Claude, Acp(String) }
enum SessionRef { Pi { session_file: PathBuf }, Claude { session_id: String, cwd: PathBuf }, Acp { agent: String, session_id: String, cwd: PathBuf } }
struct LaunchPlan { argv: Vec<String>, cwd: PathBuf, env: BTreeMap<String,String>, files: Vec<GeneratedFile>, session_ref: SessionRef }

// Implemented for Pi (demi-adapters::command, pi::PiCodec):
enum AgentCommand { Send{text, mode: Auto|Steer|FollowUp}, Interrupt, Compact{instructions}, SetModel{provider, model},
                    SetThinking(String), Respond{native_id, response: InteractionResponse},
                    GetState, GetStats, GetCommands, Hydrate }
impl PiCodec {
    fn new(agent_id, launch: u32, session_id, cwd) -> Self;
    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Decoded /*Event(AgentEvent) | Response(PiResponse)*/>;
    fn encode(&mut self, cmd: &AgentCommand) -> Result<Vec<String>, EncodeError>;  // lines only; allocates ids, changes no state
    fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent>;  // the logged stdin side: answers, cancels, ids
    fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent>;   // Pi dialog timeouts, driven by log times
    fn next_deadline(&self) -> Option<Timestamp>;
    fn finish(&mut self) -> Vec<AgentEvent>;     // the harness died: close open tools, expire open dialogs
}
// demid sees only these (demi-adapters::driver; Pi: pi::{PiHarness, PiDriver}, which wraps PiCodec):
trait Harness {
    fn id(&self) -> HarnessId;
    fn new_session(&self, agent) -> SessionRef;      // Pi: pi-sessions/<id>/<id>.jsonl
    fn session_dir(&self, agent) -> PathBuf;         // bounds drift settlement
    fn argv(&self, &Launch{agent, session, model, thinking, headless}) -> Result<Vec<String>>;
    fn driver(&self, agent, launch: u32, cwd) -> Box<dyn Driver>;
    fn settle(&self, &Drift{trace, original, session_dir, since}) -> (SessionRef, Option<String>);  // §8
}
trait Driver {   // one launch's codec state
    fn encode(&mut self, &AgentCommand) -> Result<Vec<String>>;
    fn decode(&mut self, line, at) -> Vec<Output /*Event | Probed | Hydrated(Result<Hydration>) | QueueCleared(Vec<String>)*/>;
    fn decode_input / expire / next_deadline / finish;  // as PiCodec
    fn is_busy(&self) -> bool; fn has_open_requests(&self) -> bool;
    fn idle(&self) -> Idle /*Confirmed | Unconfirmed: probe with GetState | AwaitingReceipts*/;  // attach release
}
// Still to come: images and `origin` on Send (origin rides in `_meta.demi`), Claude's Interrupt{cancel_queued}, and
// capabilities once Claude is the second implementation. Demi's identity env (DEMI_*) stays in the daemon.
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
| Interrupt | Cancel every open dialog (`cancelled:true`), then `clear_queue`, then `abort`. `abort` alone neither cancels a pending dialog (its response never arrives) nor runs queued follow-ups (they wait for the next prompt; Pi 1.2.0's docs say otherwise, REFERENCE › Pi). The cleared texts go back into the originating agent's draft: `Output::QueueCleared` carries `clear_queue`'s reply, `agents.interrupt` returns it as `{cleared}`, the TUI routes it to that agent's per-agent draft (never the currently selected agent's draft) and `demi interrupt` prints it. Interrupts no client waits on (a park, `attach --force`) still drop it. | control `interrupt{cancel_queued?}` → `{still_queued, cancelled?}`; queued messages run next unless cancelled. A pending `can_use_tool` gets `control_cancel_request`. One `ctrl+c` keeps the queue, two cancel it (§12). |
| Stats | `get_session_stats` (context %, cache, cost); answers mid-turn in about 1 ms | `result.usage`/`modelUsage` per turn; `get_context_usage{detail:"summary"}` (about 20 KB, so poll at turn ends and on demand, not on a timer); `rate_limit_event` after each API response; `get_usage` only tolerantly (`limits[]`, `rate_limits.five_hour\|seven_day`; network call, unstable) |
| Status | `agent_settled{aborted}` is the edge (`agent_end` arrives in the same millisecond; drop or trim it); `get_state.isStreaming` | `session_state_changed` idle / running / requires_action drives `RunStatus`, not Demi's own sends: the CLI starts **autonomous turns** when a background Bash or Agent finishes (`result.user_message_uuids: null`), and stays `running` across queued turns. `requires_action` preceded every `can_use_tool`. |
| Compact | `compact{customInstructions}` | `/compact` prompt; `compact_boundary` |
| Questions | `extension_ui_request` select/confirm/input/editor. An optional `timeout` (ms) makes Pi auto-resolve the dialog with no close event (Pi docs; carried as `_meta.demi.timeoutMs`); replies to unknown ids are silently ignored. | `can_use_tool` (permissions and AskUserQuestion); `control_cancel_request` withdraws one; late answers are ignored. `elicitation`, `request_user_dialog` unexercised. |
| MCP | owner's `mcp` extension snapshot env | strict config file: drops project, claude.ai connector and plugin MCP servers; runtime `mcp_set_servers`/`mcp_toggle` |
| Attach | `pi --session <file> --session-dir <D>` plus the session-trace hook (§8) | `claude --resume <id>` from the recorded cwd; the first interactive run in a never-trusted cwd shows Claude's trust prompt (§8) |
| Hydrate (no usable log) | Relaunched headless Pi answers `get_entries{since?}`, `since` being the session file's last entry when the TUI started; select the raw parent chain from `leafId`, not the compacted context. Return appends only attached changes, or, on a session switch, a "new session" notice and the whole new session (§6 Hydration). A missing file is an empty transcript. | parse `~/.claude/projects/<encoded cwd>/<id>.jsonl` with the leaf-walk recipe in [REFERENCE › Claude sessions](REFERENCE.md#claude-code-headless-v21310) |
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

  M1 as built (ticket 22): the cap lives in the shim, the only reader of Pi's stdout, so the log, the daemon's live reader and every replay (daemon restart, history, subscribe) stay bounded with no second check. The shim holds at most 8 MiB + 1 byte of a line; a longer one is logged as an `x` record, `<bytes>\t<first 1 KiB>` (§4 Log). The driver gets it through `Driver::decode_oversized(head, bytes)`: an oversized `agent_end` (recognised by Pi's `{"type":"agent_end"` prefix) is skipped silently, since its messages were already streamed and `agent_settled` ends the turn; any other oversized record becomes a warning notice "dropped an oversized Pi record" with its size and first 200 bytes. An oversized `get_entries` answer fails that hydration: one warning notice in the transcript ("couldn't load Pi's session after attach", with the size), the lease `failed` with the same reason, and the agent goes idle; no generic warning is added. Other dropped records lose their content (an oversized `tool_execution_end` leaves its tool to be closed as failed at settle). Logs written before ticket 22 can still hold larger records, which are read whole. Untested Pi versions get no warning (dropped, Round 7). The stderr tail goes into an `interrupted` agent's reason (§4 Resume).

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

**Hydration.** For sessions Demi ran, rebuild the transcript from the retained shim logs if they cover the whole session (open-questions default: Claude history). Otherwise use the harness path in the table. Turns made while attached are never in shim logs, so the transcript re-hydrates from the harness after every attach. See the log-retention gap in §14.

M1 ticket 17: Pi hydration is **display-only**. After the RPC writer exits and before the TUI starts, Demi reads the id of the session file's last complete entry into the persisted lease (`since`). After the TUI exits, the relaunched RPC Pi answers `get_entries{since}`; the adapter walks back from `leafId` to `since` and appends that suffix. Every Pi append moves the leaf and loading sets it to the last entry, and Demi sends no navigation commands, so `leafId` is always the last entry Demi sees. If the walk does not reach `since`, the user navigated in the TUI and typed there: the new branch's entries are appended after a "branch changed in Pi" notice. A session changed while attached (or nothing saved) is read whole and appended after a "new session" notice; the earlier display history stays (owner, Round 7; ticket 23). The notice is an ordinary ACP `Notice` entry, display-only like the rest. Without `since` the adapter cannot tell a switch from a session with nothing saved, so the latter also gets the notice. Compaction entries become completed ACP compaction markers; pre-compaction messages stay visible; `custom_message` entries shown by Pi become notices. Nothing hydrated is sent back to Pi.

Request ids are plain `d<n>`; the logged request's `since` decides suffix versus full read (both append), so log replay and `transcript.get` paging rebuild the same display without a fresh read. Only a Resuming lease hydrates. A full read fetches every entry (Pi has no limit/reverse query); ordinary attaches fetch only new entries. These semantics are fake-tested and checked against installed Pi 1.2.0 docs/source, not live Pi.

**Testing.**
- Codec tests replay `fixtures/<harness>/*.jsonl` and snapshot the normalized events. Recording fixtures needs the owner's authorization.
- A scripted fake harness (spirit: the owner's `subagent/fake-rpc.ts`) speaks the Pi and Claude protocols for shim, daemon and attach tests, with no network or credentials.
- M1 as built: the five Pi fixtures contain only `bash` and `ask_user_question` tools and no thinking or compaction, so those decode paths and edit diffs from real Pi records are untested. The fake drains all busy steers at once (Pi's default is one at a time), never loads an existing session (so gap 27 can't be reached), and attach tests use a Python fake zmx and interactive host.

## 7. Normalized vocabulary

Every layer above the adapters speaks this vocabulary: the daemon, clients, renderer and bridge. It is ACP `session/update`-shaped and extended with steering, stats, widgets and compaction. **Owner (default R): use the ACP schema types.** `demi-protocol` depends on `agent-client-protocol-schema =1.12.0` (types only, serde + schemars; not the `agent-client-protocol` connection runtime) for transcript items, live updates (`SessionUpdate`: message/thought chunks, `ToolCall`/`ToolCallUpdate` with `ToolKind` and `Diff`, `Plan`, `UsageUpdate{used, size, cost}`, `AvailableCommandsUpdate`, `SessionInfoUpdate`), permission requests and elicitation forms (including multi-select). Demi-only data (agent rows, lifecycle, leases, daemon API) stays Demi types. Unstable ACP features stay off unless needed.

**As implemented (tickets 02, 05, 16):**
- `AgentEvent` = `Update(acp::SessionUpdate)` | `Status{status, detail}` | `Usage(UsageSnapshot)` | `Widget{key, lines?}` | `StatusLine{key, text?}` | `InteractionOpen(InteractionRequest)` | `InteractionClose{request_id, outcome}` | `Hydrated` | `Raw(json)`. `Hydrated` marks a display snapshot application and tells clients to refresh `transcript.get`; it is not transcript content. Cache counters live in Demi's `UsageSnapshot` (ACP's `UsageUpdate` has none); run status stays a Demi type because ACP's state updates are unstable.
- `_meta.demi` (`DemiMeta`) carries exactly: `origin`, `multiline`, `parentToolCallId`, `toolKind` (delegate, todo, mcp, question: the kinds ACP's `ToolKind` lacks) and `timeoutMs`.
- Streaming text is ACP message/thought chunks keyed by message id (`L<launch>m<k>` for Pi); tool calls are `ToolCall` then `ToolCallUpdate`s. `TranscriptEntry{at, update}` is one coalesced item. The reducer that merges chunks and tool updates into entries is `demi_protocol::transcript::Transcript`.
- `origin` has no producer yet, so the resume message renders as owner text.
- An unknown ACP `sessionUpdate` tag fails the whole event, so client and daemon must share a protocol version (`hello`).

The enums below are the original **conceptual** vocabulary, kept for the mapping rationale; where they differ from the list above, the list and the Rust types win.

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
    Hydrated,                                            // refresh transcript.get after display hydration
    Commands(Vec<Command /*name, description, source*/>), Raw(Json),                // Raw: debug pane only
}
enum RunStatus { Starting, Idle, Thinking, Tool, WaitingInput, Compacting, Retrying, RateLimited, Error }
struct UsageSnapshot { input, output, cache_read, cache_write: u64, cost_usd: Option<f64>,
    context: Option<{ used: Option<u64>, window: u64, percent: Option<f32>, auto_compact_at: Option<u64> }>, model, at }
```

The registry stores the latest `UsageSnapshot` and status for each agent. Transcripts are served by hydration plus the live stream. Demi keeps no second conversation copy on disk. Ticket 15 keeps only the current live launch's transcript/ring resident (a hydration snapshot may include earlier display history); finished history is reduced lazily per page and dropped after the response (§4 Daemon restart, §5 History).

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
    timeout_ms: Option<u64>,                       // harness-imposed only (Pi `timeout`)
}   // implemented as RequestBody = acp::RequestPermissionRequest | acp::CreateElicitationRequest (form);
    // Pi dialogs are one-property forms: `answer` is an enum (select), boolean (confirm) or string (input, editor + multiline)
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
- never expire on a Demi timer (owner, Q10/Q35); the parent answers or escalates, and the owner can always answer. A harness-imposed timeout is different: a Pi dialog with `timeout` resolves itself inside Pi with no event, so demid closes the request as `Expired` at that deadline (§5 Snapshot then subscribe) rather than leave a dead request in the inbox;
- close as `Cancelled` when the harness withdraws them (Claude `control_cancel_request`) or Demi cancels them on interrupt, park or attach; an answer that arrives afterwards is ignored by the harness and shows as `expired`.

Any agent's parent may answer its requests; there is no `Human`-only marking (owner, Q35). Requests decode as ACP `RequestPermissionRequest` or form `CreateElicitationRequest` (`demi_protocol::interaction`); the struct sketch above is conceptual.

## 8. Attach

Neither harness can attach a TUI to a running headless process, and neither locks its session file. Each agent therefore has one **control lease**: at any moment exactly one process drives the session.

```
headless ─attach.begin─▶ releasing ─child exited─▶ attached ─TUI exited─▶ resuming ─▶ headless
```

| State | Behaviour |
|---|---|
| releasing | Wait for idle by default, keeping requests answerable, or interrupt with `--force`. Close stdin only after prompt receipts and a fresh idle sample, then wait for the shim to exit. Restart keeps this wait. |
| attached | demid creates and watches the zmx session; the client only attaches. The human can detach (`ctrl+\`) and come back; `attach.end` reports status but never ends the lease. Launch env omits `DEMI_HEADLESS` and adds `DEMI_SESSION_TRACE`. The transcript is frozen until return. |
| resuming | After the interactive process exits and releases `shim.lock`, settle the `SessionRef` (drift rules below), relaunch idle headless and re-hydrate. No task or resume prompt is sent. |
| crash while attached | A live zmx session or held lock retains the lease. A missing session and free lock return through `resuming`, with a notice if there is no exit receipt. Probe errors retain the lease; the owner can explicitly `--release` once neither writer nor session is live. |

**M1 as built** (contract: [`crates/demi-daemon/ATTACH.md`](../crates/demi-daemon/ATTACH.md)):
- API: `attach.begin(id, force: bool)` (`force` = interrupt) returns `{leaseId, argv, cwd, env, unsetEnv, zmxSession}`; the client runs `argv` and removes each `unsetEnv` key. There **is** an `attach.end(id, leaseId)`, but it only reports status after the client returns; it never releases the writer. It first checks zmx and the lock itself, so right after Pi exits it reports `resuming`/`completed`, not the lease as retained. `attach.status(id)` returns the lease or null. `attach.release(id)` (CLI `demi attach --release <agent>`) is the escape hatch for a stuck lease: refused while `shim.lock` is held or the zmx session is listed (a zmx probe error alone doesn't block it); otherwise the lease becomes `failed` and the agent `parked`.
- States: `releasing`, `attached`, `resuming`, plus `completed` and `failed`, persisted in `attach_leases` before each external step. zmx sessions and files are named per lease (`demi-<id>-<lease>`, `attach.<lease>.exit`, `session-trace.<lease>.jsonl`).
- Release: with the default wait, open dialogs stay answerable through `requests.respond` until the turn settles, and `agents.interrupt` ends the wait; `force` cancels dialogs, clears the queue and aborts up front. Release needs every logged prompt's own receipt and then an idle `get_state` sampled after them (Pi handles RPC commands concurrently). While a lease is active, `send`, `stop`, `kill` and `resume` are refused. A receipt-less release keeps waiting; a zmx probe error keeps the lease. `attach.release` ends a stuck lease only once the lock is free and zmx does not list the session.
- The transcript is **paused** while attached and catches up after detach/exit (§6 Hydration). Owner, Round 7: this is the intended behavior; live session-file tailing is dropped. A session switch keeps the earlier display history behind a "new session" marker (ticket 23).
- Drift settlement (the bridge's trace, then the newest saved file in the agent's session dir) and the idle gate are the harness's (`Harness::settle`, `Driver::idle`); the lease and zmx stay in the daemon.
- A daemon restart during a default wait keeps waiting under the persisted lease: stdin is closed only once the replayed codec confirms idle, never on a busy agent. Once the turn settles the zmx session is created with no client, as when the TUI quits during a wait.
- Writer exclusivity (owner decision B) is the lease plus `agents/<id>/shim.lock`. The RPC shim holds it for its life; inside the zmx session, `demi attach-exec --lock … --exit … -- <pi argv>` takes it (non-blocking; exit 125 if held), runs interactive Pi as a foreground child with default SIGINT/SIGQUIT/SIGHUP (it ignores them itself while waiting), and atomically writes `{code, signal}` to `attach.<lease>.exit`. The lock fd is close-on-exec, as in the shim. The kernel drops the lock if the helper dies, so there is no PID judgement and no state to remove by hand. While a lease is `attached`, a held lock means the helper, not a live RPC shim; a late zmx create whose helper loses the lock to an RPC shim never starts Pi. Session gone plus a free lock ends the attach: `resuming`, with a notice if the receipt is missing.

Restart during release, the writer fence and `sh` wrapper, and a lease escape hatch were resolved by ticket 18 (the hydration source by ticket 17, §6); see [docs/audit-m1/](audit-m1/2-adapters-attach.md).

**zmx contract** (zmx 0.8.1, verified in S3). Every call runs with `ZMX_DIR=<runtime>/zmx` (short, and keeps Demi's sessions apart from the owner's) and with `ZMX_SESSION` **unset**: when Demi itself runs inside zmx, an inherited `ZMX_SESSION` makes `attach` try to switch the current client, and it fails.

| Step | Command |
|---|---|
| create (demid) | `zmx attach --labels demi_agent=<id> demi-<id>-<lease> <demi> attach-exec --lock <agentDir>/shim.lock --exit <agentDir>/attach.<lease>.exit -- <pi argv…>` with null stdin, no shell and no `--` before the session name. The client returns at once and the helper/harness keep running in a zmx PTY. Real zmx 0.8.1 ran the old `sh` wrapper with dummy commands only (audit 2); this helper is fake-zmx and PTY-tested, not yet run under real zmx. |
| attach (TUI) | `zmx attach demi-<id>` in the foreground (`space a`), or in a kitty tab (`space A`). `ctrl+\` detaches: the client exits 0 and the session survives. |
| exit watch (demid) | The session disappears within about 1 s of the harness exiting. `zmx wait demi-<id>` blocks until then but exits 1 ("disappeared before completing") and loses the exit code, hence the helper's receipt; polling `zmx list` also works (M1 as built: timeout-bounded `zmx list` probes every 250 ms for the whole attach). `zmx history` is gone after exit (only `$ZMX_DIR/logs/demi-<id>.log` remains). Don't use `zmx run`: it types into a login shell that outlives the harness. |

**Session drift while attached.**
- **Pi:** `/clone` writes a new file in `--session-dir` at once (`parentSession` = the old file); `/new` switches to a new file that appears only after its first message. The attached launch loads `demi-bridge`'s session-trace hook (M1 ships just this part of the bridge), which appends Pi's `session_start` and `session_shutdown` events to `DEMI_SESSION_TRACE`. Pi 1.2.0's `session_start` carries `{reason, previousSessionFile?}` and no `sessionFile`, so the hook records the active file from `ctx.sessionManager.getSessionFile()`; `session_shutdown` carries `{reason, targetSessionFile?}`. At exit, the new `SessionRef` is the last *saved* `session_start` file (an unsaved `/new` is skipped), or unchanged if there is none. Without a trace, take the newest `*.jsonl` in D modified after attach start that has a non-empty message entry; otherwise keep the old ref and warn. Show a notice ("session changed while attached: new/clone/resume"). A `/resume` into a file outside D is caught only by the trace. `/tree` moves inside one file change what the headless child continues from, so the view re-hydrates.
- **Claude:** `/resume` or a fork while attached changes the session id. **Decided (gap 3):** attached Claude launches get a `SessionStart` hook through a per-process `--settings` file (never the owner's settings files) that appends the current session id to `session-trace.<n>.jsonl`, like Pi's trace; at exit, cross-check with `claude agents --json`. Verify in M4.

**Claude hazards.**
- Resume from the recorded cwd: session ids are namespaced per project dir, and reusing `--session-id` in the same cwd fails with "already in use".
- `-p` does not ask for or record workspace trust, so interactive attach may show Claude's trust prompt. The original session's follow-up probes observed that trust on a **parent** covers its children, that `--trust-workspace` is rejected by the main CLI, and that `CLAUDE_BG_WORKSPACE_TRUSTED` has no effect on interactive trust; these probes do not establish that no other pre-trust mechanism exists. **Headless workers never see the dialog:** `claude --help` states it is skipped in non-interactive mode (`-p` or non-TTY stdout). It appears only when attaching. Owner (Q34): no setup command (too much friction); prefer launching with trust disabled, otherwise prompt the user and write the file. No interactive skip flag exists (above), so **proposal:** before an attach, Demi reads `~/.claude.json`; if neither the cwd nor an ancestor is trusted, it asks once in the TUI ("Trust <workspaces root> for Claude?") and on yes writes that root's `hasTrustDialogAccepted: true` (re-read, then atomic replace; covers every workspace under it). On no, attach anyway and let Claude's own dialog appear. Hazard: running Claude processes rewrite `~/.claude.json`, so a concurrent write can be lost; re-check after writing. Shared-mode agents use their repo's existing trust. Demi writes `~/.claude.json` only after this explicit yes.
- A second writer forks the session silently (§6), so attach and resume both check `claude agents --json` first.
- **Background tasks (gap 20, decided):** Claude starts turns by itself when a background Bash or subagent finishes, so `attach.begin(if_busy: wait)` waits only for the current turn to settle. If background tasks are still running (`background_tasks_changed`), the client is told and offered: attach anyway (the tasks carry on under the interactive TUI, which resumes the same session), keep waiting, or interrupt.

Unicode box drawing survives zmx byte-exact (S5). Kitty graphics after a reattach, and closing the terminal while a client is attached, are untested.

Live attach would need one of: an upstream feature that connects a TUI to a running RPC process (it doesn't exist); running every agent in a PTY and screen-scraping it, which loses structure; or Demi owning terminal emulation. All three are rejected. Steering and answering without attaching cover most reasons to attach.

## 9. Workspaces

A workspace is a separate entity from an agent. Several agents can share one (an implementer and a reviewer), and a workspace outlives its agents until it is landed.

```rust
struct Workspace { id, repo_root: PathBuf, path: PathBuf, vcs: Jj|Git|None, mode: Isolated|Shared,
    owned: bool,                                   // Demi created the dir => Demi may delete it
    jj: Option<{workspace_name /*demi-<id>*/, base_commit, colocated: bool}>, git: Option<{branch, base_commit}>,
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
| Create | `jj --config snapshot.auto-update-stale=false workspace add --colocate --name demi-<id> -r <base commit> <path>`. **Colocated by default** (owner, default F): the central workspace is also a real git worktree with `.git`, for tools that expect worktrees. Verified on jj 0.46.0 in a disposable repo: `--colocate` at a path outside the repo creates the git worktree (`git worktree list` shows it), and `jj workspace forget` removes it. `--colocate` is passed when the source repo is itself colocated (a `.git` at its root); a non-colocated jj repo gets a plain jj workspace (ticket 07). `<base>` defaults to **`trunk()` of the target repo** and is resolved to exactly one commit id before `workspace add`; bases that resolve to the root commit are refused. That commit is stored as the diff base, so a moving trunk doesn't change the diff. The dispatcher (or human) may pass any revset per dispatch. Nested dispatch (Q38): when the inherited parent identity and cwd identify a Demi workspace, Demi snapshots the parent, runs `jj new` there, then bases the child on frozen `@-`. An explicit base wins and skips the parent checkpoint. The child is grouped under the owning repository, not under the parent's workspace path. |
| Observe | On settle, `jj diff --from <base commit> --to @` runs inside the agent's workspace, snapshots its working copy and persists the diffstat for the tree. `workspaces.diff` / `demi diff <agent>` returns the full git-format diff and refreshes the diffstat. The owner's checkout is not used for the nested parent checkpoint; queries against a repo use `--ignore-working-copy`. `jj workspace add` cannot (jj 0.46 refuses it under `--ignore-working-copy`), so creating a non-nested workspace snapshots the owner's working copy like any jj command. When an agent exits, Demi snapshots its workspace too. |
| Land | **Owner only (Q14):** merging into trunk is the owner's job, done with jj; Demi has no land action (Q37). Directors may create workspaces as needed. Conflicts are reported as jj conflicts, and resolving them is a dispatchable task. |
| Forget | `workspaces.forget` / `demi forget <agent>` refuses while agents still use the workspace, naming them. It first snapshots the workspace directory so unsaved edits survive as a visible commit (with `--delete-dir`, a failed snapshot refuses the forget), then forgets the jj workspace and keeps the directory by default. `--delete-dir` explicitly requests deletion, also later on an already-forgotten workspace, and is accepted only for a Demi-owned path under its workspaces root. Never automatic after landing. |
| Stale | Surface the stale state and offer `jj workspace update-stale`. Never run it while the agent is mid-turn. |
| Concurrency | The op log merges concurrent operations. Never point two writers at one change. |

**M1 as built:**
- `workspaces.diff` / `workspaces.forget` and `demi diff` / `demi forget` are reachable. Diffstat snapshots and persists on settle; running diff refreshes it. Forget (shared with `agents.remove` `workspace:forget`) refuses while any workspace user (a member, or an agent whose cwd is inside it) is queued, starting, running, attached, or interrupted, or still has a live shim or attach lease. Parked, stopped, exited, or failed agents do not block it; their rows remain, but launch attempts fail after their workspace is forgotten. The directory is kept unless `--delete-dir` is explicitly supplied, and ownership is granted only after successful workspace creation.
- A settle, agent exit, `demi diff` or `demi forget` snapshots the agent workspace, so reviewing `jj diff -r demi-<id>@` from the owner repo sees the actual settled edits.
- Bases that resolve to jj's root commit are refused with a request for a non-root `--base`.
- An explicit base always takes precedence over the frozen-parent default.
- Nested dispatch is grouped under the owning repository. Without an explicit base, Demi snapshots and checkpoints the parent workspace (`jj new`) and pins the child to frozen `@-`; with an explicit base, it skips the parent checkpoint. Both nested paths run workspace creation from the parent workspace, leaving the owner's checkout untouched.
- The not-a-repo badge and a configurable root don't exist; a not-a-repo `--isolated` dispatch fails asynchronously (§4 Spawn).



**git-only repos (owner, Q15; M3, not built in M1, where a git-only repo makes the agent `failed`):** before the first isolated dispatch into a repo with no jj, Demi asks whether to run `jj git init --colocate` there; it never does so without a yes. On yes the repo is a colocated jj repo and everything above applies. On no, the git fallback:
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
| Pi + owner's `mcp` extension | **Explicit names (Q12, gap 14 decided):** the extension gains a generic CLI flag (via `pi.registerFlag`), `--mcp <name,…>`. With the flag, exactly the named servers are enabled for that process and saved enable state is ignored; an unknown name gives a warning notice and is skipped, and Pi still starts. Nothing Demi-specific. **`inherit` (gap 29 decided):** `demi-bridge` calls the shared child-environment registry (`collectSubagentEnvironment()`, `Symbol.for("pi-extensions.subagent.environment-providers.v1")`, from the owner's `subagent/environment.ts`) at dispatch and passes the result as the worker's `env`; the `mcp` extension's existing `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT` handoff (server names plus config hashes, no credentials) then enables the same set in the worker. No change to the `mcp` extension. Verify in M2 that a worker in another repo's workspace accepts the snapshot (the hash covers each server's config). |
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

**M1 as built (ticket 23).** None of this section is built: profiles, MCP selection and limits are M2 scope (owner, Round 7). `SpawnSpec` keeps the `profile`, `mcp` and `limits` fields, but `agents.spawn` rejects a spec that sets any of them, with an error naming the field and saying it arrives in M2 ("spawn field `profile` is not supported in M1; it arrives in M2"), rather than ignoring it. `demi dispatch --profile` and `--mcp <names>` exist only to give that error; there is no CLI form of `limits`. A spawn uses the harness's own defaults and whatever MCP servers Pi enables itself.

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
| `send` | `agent_id, message, mode? (auto: steer when busy, else a new turn / steer / follow_up)` | disposition |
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

**Rate limits (owner, Q9).** A rate-limited agent stops: lifecycle `Stopped{RateLimited}` (the harness process is parked to free memory), with the reset time if the harness reports it. Resume works as for `interrupted`. It is not queued and Demi never switches harness. **Detection (gap 28, decided):** Pi retries provider errors itself; when `auto_retry_end{success:false}` reports a `finalError` matching a configurable pattern list (default: `429`, `rate limit`, `usage limit`, `quota`, case-insensitive), the agent becomes `Stopped{RateLimited}`; any other exhausted retry is `Error`. Claude: `rate_limit_event` with status `rejected` (shape verified in M4). Record the real message text the first time one happens naturally; never provoke one. The director gets a settled result with that status and decides with the owner how to resume: wait and Resume, or dispatch a new agent (any harness) handed the stopped agent's session ref/transcript path. Cost is always shown (tree, `agents` rows, stats). M1 as built: nothing produces `Stopped{RateLimited}` (an exhausted retry is `Error` with a notice); the tree includes cost when reported and space permits, and the focused header shows it.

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

M1 as built (ticket 23): only the human dispatches (`demi dispatch`, `agents.spawn`). A spawn that sets `profile`, `mcp` or `limits` is rejected with an error naming the field ("arrives in M2"), at the API and through `demi dispatch --profile/--mcp` (§10).

**Director context hygiene.**
- Results are capped and rows are terse.
- A director never receives a worker transcript unless it asks with `result full`.
- The director prompt says: parallelize independent work, prefer `shared` read-only scouts, answer worker requests it can answer and escalate the rest to the owner concisely, and never merge into trunk.

## 12. TUI

**Scope (owner):** the TUI watches and lightly steers. It shows transcripts with tool rendering, the inbox and stats. Most steering goes through a director. Full interaction with one agent means inline-suspend attach (kitty tab as the alternate). There's no PTY preview.

The TUI is built on ratatui and crossterm, with the kitty keyboard protocol enabled. Transcript cards come from `demi-render`. All bindings live in one TOML keymap (open-questions default: keymap), and the theme is Demi's own file (open-questions default: theme).

**Layout**
- **Left:** the agent tree. Directors are shown with their workers nested; parked and exited agents are collapsible. The inbox count sits at the bottom.
- **Right:** the focused agent's transcript. Its header shows harness · model · thinking · workspace · diffstat · context bar. M1 as built: thinking shows "—"; diffstat appears when available, and the model comes from the spawn spec. Tree rows show live status/activity (and the selected agent's running tool name when available), context percentage and cost when reported and space permits, and `?N`; non-live rows show lifecycle, so idle is not mislabeled "running". Names sort naturally (`w2` before `w10`).
- **Bottom:** the input box, which is `demi-editor` on `helix-core`. **The behavioural spec is Helix itself** (owner: the Pi `helix-mode` extension was best-effort). Where they differ, Helix wins, including motions that select as they move, `r` keeping the cursor, `w` stopping at punctuation and newlines, `v y` on one char, `N` after `*`, and `s` selecting all matches. S6's Pi-quirk cases get rewritten to Helix expectations. `handle_key` returns an `Outcome`: `Ignored` keys fall through to the TOML keymap (editor bindings win), `Submit(Default|FollowUp)` sends, `Escape` goes to the host chain, `ExternalEditor` uses the attach suspend path, and `Yank(s)` is copied by the host (OSC 52 or arboard). The mode indicator and border colour show the send mode. The inbox `editor` request reuses the same widget.
- **Overlays:** inbox, workspace diff summary, spawn form, command palette (the agent's `/` commands), help. M1 as built: inbox and a centered, modal help overlay; clicks, scrolling and paste do not reach the hidden panes while it is open. In an inbox text form, `?` is offered to the editor first and opens help only when the editor ignores it. Other overlays are not implemented.
- **Narrow terminals:** the tree collapses into a one-line agent switcher.

**Keys (Normal)**

| Key | Action |
|---|---|
| `j`/`k` | next/previous agent (tree focus); `J`/`K` next/previous agent needing input |
| `tab` | cycle focus: tree → transcript → input |
| `,` / `.` | previous/next tool or thinking row (transcript); `enter` or click expands/collapses |
| `i` | Insert in the input box; `enter` sends (`auto`), `alt+enter` sends as follow-up |
| `space` | leader: `d` dispatch, `a` attach inline, `A` attach in kitty tab, `t` terminal in workspace, `e` `$EDITOR` in workspace, `r` inbox, `w` workspace (diff/forget), `c` compact, `m` model, `s` park, `x` kill, `p` profiles |
| `ctrl+c` | interrupt; cleared messages return to that agent's draft; press twice to also cancel queued messages |
| `g` | `gd` director, `gp` parent, `gi` inbox, `gw` jump labels |
| `ctrl+g` | edit the input in `$EDITOR` |
| `?` | open the help overlay (outside the input) |
| `q` | quit the UI from the agents pane; agents keep running |

M1 as built (no TOML keymap): `j`/`k` move between agents only with the tree focused; a bare `r` opens the inbox; a bare `g` jumps to the director (no `g` chords); the leader has `a` (attach inline), `r` (inbox), `d` (points to `demi dispatch`), `s` (park), `x` (kill, after a `y` confirmation; on a parked agent it marks it stopped, as the CLI does), `R` (resume the selected agent), `ctrl+r` (Resume all interrupted agents) and `?` (help); the status line reports each result or the daemon's refusal. `space A/t/e/w/c/m/p` and the second `ctrl+c` (cancel queued) are not built. The footer offers `? help` and shows `q quit` only in the agents pane. The input starts in Insert, Enter submits, `/` inserts a slash (no Helix search), and `0`/`$` are unbound; use `gh`/`gl` or Home/End ([DIVERGENCES.md](../crates/demi-editor/DIVERGENCES.md)). Yank uses arboard only, which can lose the clipboard on Linux without a clipboard manager. Rendered transcript and tree colors use terminal palette slots and leave backgrounds at the terminal default; this is covered by a deterministic `TestBackend` assertion for no explicit background/RGB colors, not a visual run on a real light terminal or Mac.

**Attach gestures.**
- `space a` suspends the TUI (leaves the alt screen, disables raw mode and keyboard flags), runs `zmx attach …` in the foreground, then re-initializes and redraws.
- `space A` runs `kitty @ launch --type=tab --cwd <ws> zmx attach demi-<id> …`, which needs `allow_remote_control`. Kitty is the only built-in terminal (owner, Q16), behind a small terminal strategy (open a tab or window with a command and cwd), so Ghostty or WezTerm can be added later as another implementation without touching callers. Editor and diff viewer are configurable commands.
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

They are debounced per agent, and suppressed for the agent focused in a visible TUI. M1 as built: the TUI emits a terminal BEL once when one or more newly opened requests arrive through the subscription (or reconnect snapshot); questions already open at startup do not ring. This is not yet suppressed for the selected agent; desktop notifications and the kitty title badge are not implemented.

**Rendering.**
- `demi-render` accepts normalized `demi-protocol` transcript items only (ticket 09: `acp.rs` maps `TranscriptEntry`s to its items, and `TranscriptView::sync` re-renders only changed entries); no harness wire types, session/provider I/O, or terminal backend belong in the library. The TUI owns crossterm; the standalone spike demo uses it, but `demi-render` has neither crossterm nor tokio.
- **Density first (owner):** about 90% of tool calls collapse to one physical row, `name <state> <params…> → <summary>`. Mouse-clicking a tool row or pressing `enter` on the focused row expands it; edits show a syntax-highlighted unified diff, execute rows show wrapped terminal output, and other tool kinds expose details. Transcript items have no added blank separator rows. Thinking is a one-row, expandable tool-style item in sequence with tools; Enter or click expands it. User messages use a `›` marker and hanging indent. Full harness detail remains available by attaching.
- Layout and interaction share one row map: after wrapping, scrolling and clipping, map viewport `(column,row)` to the tool `ItemId`; expanded body rows are clickable, separators are not. Mouse and Enter toggle the same item. Return already-wrapped lines (one `Line` per screen row; do not ratatui-wrap them again). Cache item rendering by `(id, content revision, width, view, theme)` and invalidate on any key change. Rebuild the map/cache on reflow or resize; the host validates coordinates against the viewport.
- Assistant markdown uses the pinned crate stack; top-level fenced code uses the two-face `ansi` theme (terminal palette slots, not fixed RGB), and compaction appears as markers. Diff changes use red/green foreground gutters rather than background tints. Transcript, diff, and tree rendering do not set a background, so the terminal's own background is preserved. The deterministic palette test checks this with ratatui's `TestBackend`; it does not validate contrast on every terminal palette or replace the real-Mac check. The current renderer choice, quality caveats and engine trade-off are in [REFERENCE › S5b](REFERENCE.md#s5b-pinned-render-crates).
- **Streaming is not tail-only.** The S5b prototype re-renders the full document on each update and reports a conservative stable prefix before a top-level blank-line boundary; possible forward-link references (`[`) are held back because later definitions can change earlier spans. No tail-only cache is implemented. In tested fixtures/regressions, frozen rows did not change and final text/styles equalled one-shot output for the tested widths and both highlighting engines; cross-fence footnote numbering remains a limitation, not a universal equality guarantee. Resize recreates the stream. Incremental/context APIs and performance budgets are M1 work.
- Demi wraps tool output itself (markdown renderers typically leave code blocks unwrapped). Mermaid uses pinned `merman` (owner preference); on parse, unsupported-family or width overflow, show a notice plus the source. Use `OverflowPolicy::Error`, not `Fallback` (which produced a ~200-line key/value dump).
- S1 remains the visual reference; S5 is the historical extraction baseline, not the product dependency recommendation. Image previews are later scope, not part of the M1 markdown/diff stack.

**Performance.**
- S5b measured first-use grammar compilation in the prototype (not end-to-end first paint); no measured `<50 ms` first-paint guarantee exists. Build, binary-size and engine figures are in [REFERENCE › Crates and libraries](REFERENCE.md#crates-and-libraries).
- Only the focused transcript should render; cache settled item lines under the key above. Other agents update only their tree row, throttled to 4 Hz. M1 must set end-to-end budgets.
- M1 as built (ticket 16): no periodic snapshot polling (§5 Snapshot then subscribe). The terminal checks for input every 35 ms and redraws only on changes; pushed events are coalesced into one renderer sync per loop turn (up to 4096 notifications) so a burst does not redraw once per event. Streaming text still re-renders its whole changed message. The bounded release idle target is <1% of one core for each of TUI and daemon on the tested 2/200/400-entry fixtures; measured samples, resolution and limitations are in [PUSH-EVIDENCE](../crates/demi-tui/PUSH-EVIDENCE.md). Ticket 24 measured (release build, fake Pi, shared 4-core i5-3570K, Linux only; method and raw figures in PUSH-EVIDENCE › Measured budgets): first paint with a running daemon is a median 126 ms (max 153 ms) for both 10 and 1000 entries (the TUI loads the newest 200); cold (daemon auto-started) is 126 ms for 10 entries and 179 ms median for 1000 entries, but **cold outliers of 0.6-3.3 s occurred**, mostly with the large transcript (daemon start plus log replay; not isolated or fixed). Sustained streaming of 5000 deltas at ~155/s (fake Pi) used ~10% of one core in the TUI (9.8-12.3%) and ~4.4% in the daemon, with daemon-push-to-screen latency p50 53 ms and p95 158 ms, and 1.3-1.9 s stalls in 4 of 5 runs (unattributed). Those figures are the budget for M1; they are not guarantees, and no macOS budget has been established.

## 13. Roadmap and risks

The milestones below are the implementation plan. M1 is under way ([M1.md](M1.md)); nothing beyond its completed tickets exists. A review of this document against tickets 01–07 (2026-10-24) found no evidence against the direction; its corrections are folded into §3–§9 and §14 gaps 28–30, and summarized in STATUS.md. The owner then decided every open gap that needed a decision (2026-10-24, Round 5 in OPEN-QUESTIONS). Each milestone should end in something the owner can dogfood.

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
- M1 as built: the ticket 20 question bell is implemented; desktop notifications and the kitty title badge remain missing. Shim/harness version checks were dropped (owner, Round 7). Tickets 15–19 added history paging/retention/removal, log-backed push, `get_entries` hydration, attach/lifecycle fixes, and reachable jj diff/forget. These do not close the other documented gaps.
- *Exit:* the owner runs three Pi workers in three jj workspaces, closes/reopens the terminal, answers a question, attaches, and merges one by hand; the real-Mac check is required **last**. Linux owner checks and Mac remain pending. There is no CI (owner, Round 7); macOS behavior is unverified until the real-Mac check.

**M2: Directors.**
- Components: `demi-bridge` (dispatch/send/wait/agents/result/stop, MCP inheritance), result push, profiles, MCP scoping, limits and queueing, notifications, idle parking.
- *Exit:* a `/vibe`-style workflow runs entirely through Demi, and `/vibe` can be retired.

**M3: Review.** Conflict surfacing, stale handling, git-only repos (offer jj, else the git fallback), hunk integration, kitty shortcuts behind the terminal strategy, terminal and editor in the workspace.

**M4: Claude Code.** The Claude adapter (codec, driver, fixtures), the permission and questionnaire inbox, `demi mcp` for Claude directors, the rate-limit meter, mixed-harness dispatch.

**M5: Remote hosts** (owner, Q18: right after M4). Each machine keeps its own daemon and state; the local TUI and CLI reach a remote `demid` over SSH. Design to be written before M5; `AgentRow` gains the `host` field then.

**Later.** The ACP adapter, only once the owner actually uses an ACP agent (Q20); transcript search, budgets, images and mermaid polish. Adopting sessions Demi didn't start is out of scope (Q19).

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

*Under review (M1 audit, 2026-10-25):* audit 5 proposes re-ranking these risks: fake-harness fidelity first (every test uses the fake Pi and a Python fake zmx), macOS now urgent (C dependencies break the Apple cross-check; there is no CI, so the real-Mac check is the only macOS evidence), and a new lease-operability risk. No risk is retired. See [docs/audit-m1/](audit-m1/5-spirit.md).

## 14. Gaps and required research

Closed rows keep their number; the decision lives in the section named.

| # | Gap | Why it matters | Proposed research or spike | Blocks |
|---|---|---|---|---|
| 1 | ~~Registry schema~~ | — | **Decided: §5 Registry.** | — |
| 2 | ~~Pi session ref for a fresh agent~~ | — | **Closed (S3): §4 Spawn, §6 Launch.** Demi picks the path; the file appears at the first prompt. | — |
| 3 | ~~Session ref drift while attached~~ | — | **Decided.** Pi: the §8 trace rule; fixture-test it in M1 with the fake harness plus one live `/resume`/`/fork` check. Claude: a per-process `SessionStart` hook plus `claude agents --json` (§8); verify in M4. | M1 (Pi), M4 |
| 4 | ~~zmx contract~~ | — | **Closed (S3): §8 zmx contract.** Residuals in gap 25. | — |
| 5 | ~~Log retention vs hydration~~ | — | **Decided: §5 Log retention.** | — |
| 6 | ~~Snapshot-then-subscribe race~~ | — | **Decided: §5 Snapshot then subscribe.** | — |
| 7 | ~~Daemon discovery, start race, version skew~~ | — | **Decided: §5 Start race and version skew.** | — |
| 8 | Process survival across systemd unit teardown. S2c: stopping a `.scope` or exiting a terminal run as a `.service` kills setsid'd agents; launcher death alone does not. Sleep/wake and in-flight requests remain untested. | Agents can become `interrupted` on some Linux desktop setups. | **Decision closed (Q23):** owner accepts the risk; no Linux-only wrapper. Keep the limitation visible and test sleep/wake behavior during M1. | M1 |
| 9 | ~~Config and paths~~ | — | **Decided: §5 Config; `etcetera` XDG strategy.** | — |
| 10 | ~~Pi RPC behaviours unverified~~ | — | **Closed (S3): §6 Send, Interrupt, Stats, Questions.** | — |
| 11 | Testing strategy | — | **Mostly in place (M1):** the JSONL-driven fake Pi, codec fixture snapshots, S2b's checks ported to Rust, disposable jj repos with isolated HOME/JJ_CONFIG. Daemon, CLI and attach end-to-end tests live in `demi-it`; 13 PTY tests use Python `pty` (12 Python fake sockets, one real daemon/shim/fake Pi), not expectrl. No CI (owner, Round 7). | M1 |
| 12 | ~~`wait` vs push delivery~~ | — | **Decided: §5 Result delivery.** | — |
| 13 | **Bridge delivery while attached.** **Loading decided and implemented (owner):** Demi passes `--extension <installed bridge path>` on every Pi launch it makes, headless or attached; `~/.pi` config is never touched and plain `pi` never loads it. The current bridge only records session start/shutdown for attach drift; it does **not** connect to the daemon, send a `hello`, or provide dispatch/result tools, so it does not check bridge protocol skew. Design and implement daemon communication/result claiming in M2. | Results can be lost or duplicated, or the director is never woken. | `results.claim` over the bridge connection. | M1 (loading, for the trace hook), M2 |
| 14 | ~~MCP flag for the owner's `mcp` extension~~ | — | **Decided (owner):** `--mcp <names>` enables exactly those servers for the process, ignoring saved enable state; unknown names warn and are skipped (§10). Small PR to `pi-extensions` at M2. | M2 |
| 15 | ~~Extension exclusion~~ | — | **Owner (Q12): leave extensions alone.** S3 saw no crashes with defaults. The `--no-extensions` allowlist is optional memory tuning only. | — |
| 16 | ~~Notifications without a desktop session~~ | — | **Decided: §5 Notifications.** | — |
| 17 | **Claude headless residuals** (most claims verified in S4): `elicitation`, `request_user_dialog`, multi-select AskUserQuestion, auto-compaction, `rate_limit_event` warning/rejected states, `--fork-session`, `stop_task`, hooks registered via `initialize`, leaf choice on resume (`last-prompt.leafUuid` vs file order), whether `now` hard-aborts tools that can't be backgrounded, `get_usage` field stability. | Adapter capabilities and hydration edge cases. | **Pre-authorized by the owner for M4:** live fixture recording on S4 terms (Haiku, low effort, subscription, disposable `/tmp` repos, scrubbed, owner checks fixtures before commit, about $0.10). Rate-limit states only if they occur naturally. | M4 |
| 18 | ~~Attach for harnesses without a TUI~~ | — | **Decided (owner, Q20):** the ACP adapter waits until the owner uses an ACP agent; for `attach: false` agents, hide `space a`/`A` and offer only the workspace terminal and editor. | Later |
| 19 | ~~Pi idle cache-warming spend~~ | — | **Closed (S3): not applicable by default.** Idle warming needs `cacheWarming:"idle"` and an Anthropic model; parking is for memory only. | — |
| 20 | **Claude autonomous turns:** background Bash and Agent completions start turns Demi didn't send (`result.user_message_uuids: null`). | Status, result delivery and inbox must not assume every turn has a Demi send. | Codec and driver treat them as ordinary turns (§6, §7); fixture-test with `stream-now-backgrounds-bash`. **Attach decided:** wait for the turn, then warn about running background tasks (§8). | M4 |
| 21 | ~~Claude trust prompt on first attach~~ | — | **Owner (Q30, Q34):** headless skips trust natively; on attach Demi prompts once and writes the workspaces-root trust entry on yes (§8). No setup command. Concurrent-write hazard to verify in M4. | M4 |
| 22 | ~~Claude config inheritance~~ | — | **Accepted by owner (Q31):** plugins, user hooks and CLAUDE.md intentionally load in workers, including under strict MCP. | — |
| 23 | **macOS on real hardware:** no Mac run yet. Unverified: launchd reparenting on Kitty.app quit, notify-rust's ObjC half and bundle id, zmx on macOS, kitty remote control, and whether `periodic` tmp cleaning touches live sockets. | macOS is first-class. | Guided real-Mac check **last, before M1 exit** (Q28); remind the owner. Linux-only evidence does not establish macOS behavior; there is no CI. | M1 exit |
| 24 | ~~C build dependencies~~ | — | **Accepted (owner):** builds need a C compiler for `helix-core`'s `tree-house` (Xcode CLT on macOS); highlighting stays pure-Rust `fancy`. M1 still pre-warms common grammars off the UI thread and lists the grammars two-face excludes. | M1 |
| 25 | **zmx residuals:** kitty graphics after reattach; terminal closed while a client is attached; the `demi attach-exec` lock/receipt helper under real zmx (fake-zmx and PTY-tested only; the earlier `sh -c` wrapper ran on real zmx with dummy commands, never Pi). | Attach polish; exit codes. | Owner-run check in [DOGFOOD.md](DOGFOOD.md); ticket 18's helper is not claimed as tested under real zmx. | M1 |
| 26 | ~~Vendored Codex upkeep~~ | — | **Moot:** no vendoring (owner). See S5b for pinned crates. | — |
| 27 | **Pi orphan tool call:** closing stdin with a dialog pending leaves a `toolUse` with no result in the session. Pi reopens it; how the next turn treats it is untested. | Resume after a crash or kill mid-dialog. | Park cancels dialogs first, so only crashes hit it; add a resume fixture in M1. | M1 |
| 28 | ~~Rate-limit detection (Q9)~~ | — | **Decided (owner):** a configurable pattern list on Pi's final retry error; Claude `rate_limit_event` rejected (§11). | M2 (Pi), M4 |
| 29 | ~~MCP `inherit` for a Pi director~~ | — | **Decided (owner):** reuse the shared child-environment registry and the `mcp` extension's existing snapshot handoff; no change to the extension (§10). Verify the cross-repo hash in M2. | M2 |
| 30 | ~~Base for nested dispatch~~ | — | **Implemented (ticket 19):** an authenticated nested dispatch snapshots and checkpoints the parent workspace, bases the child on frozen `@-`, and groups it under the owning repo. An explicit base wins; other dispatches default to `trunk()`. Root-commit bases are refused (§9). | ~~M2~~ |
