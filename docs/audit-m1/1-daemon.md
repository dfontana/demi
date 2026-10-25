# Audit 1: process model, daemon, shim (DESIGN §3–5; M1 tickets 03, 06, 08)

Method: I read the code under `crates/demi-shim`, `demi-daemon` (core plus `pi_plan`), `demi-protocol` (`daemon`, `ids`, `transcript`), `demi/src/{lib,client}.rs` and the three `demi-it` test files, and checked dependencies with `cargo tree`. I built nothing and ran no tests. "Verified" below means confirmed in code or with a command. "Inference" means a reasoned consequence that I did not run.

## 1. Verdict

The core premise held up. The shim stayed protocol-ignorant and small. Treating logs as the truth, with stdin logging and replay from seq 1, works, and it is tested for replay equal to live, cursors included (`demi-it/tests/daemon.rs:549-594`). `cargo tree` confirms the §3 dependency rules for protocol, shim, adapters and render. A grep finds no `cfg(target_os)` anywhere in `crates/`. Three claims did not hold: "small durability machinery", "replay only the current launch", and the claimed M1 surface (workspace forget/diff, retention, shim version skew, harness-crash classification). The daemon is also Pi-shaped throughout.

## 2. Deviations

1. **Medium: a harness crash is labelled `exited`, not `interrupted`.** §4 (l.237) says Resume applies to a "shim or harness crash". In the code, any exit file gives `Exited` (`agent.rs:1294`, `daemon.rs:193-196`). `resume` only sends the resume message when the agent is `Interrupted` (`agent.rs:952`). So if Pi is OOM-killed mid-turn, it shows as `exited`, and a resume gets no "this was not a rejection" message. The exit code and signal are stored (`launches.exit`) but never shown. This is worse than the design. Fix the code.
2. **Medium: a restart replays every launch of every agent, not just the current one.** §4 (l.233) says only the live launch replays. `restore` replays all past launch logs into memory (`agent.rs:508-554`, `shim.rs:57` reads whole files), and each actor keeps its full `Transcript` plus a 10k-event ring. That contradicts §7 l.488 ("Demi keeps no second copy"). With no retention and no `agents.remove`, startup time and RSS grow with lifetime history (inference). This is neutral now and gets worse with use. Change the code (lazy hydration) or the docs.
3. **Low: the API shapes drift from §5 (l.262-272).** `daemon.shutdown` takes no `park` and calls `process::exit` (`server.rs:122-130`). `DaemonStatus` has no `shims` or `rss` (`protocol/daemon.rs:191`), yet the §13 memory-risk signal relies on RSS. `events.subscribe` returns `{}`, with no subscription id, `kinds` or `unsubscribe` (`server.rs:131-139`). `SpawnResult` is `{id, name}` (l.157). `send` has no `origin` or `images`, and `interrupt` has no `cancel_queued`. Neutral. Update the §5 sketch.
4. **Low: the crate graph differs from the §3 table.** `demi-daemon` depends on `demi-shim` (`Cargo.toml:13`), only for `private_dir` (`daemon.rs:221`, `attach.rs:184`). `demi-it` depends on `demi` and `demi-fake`, not on daemon, shim and fake (§3 l.144-145). Neutral. Fix the docs or move the helper.
5. **Low: the shim binds a second socket.** It binds `<agentDir>/shim.sock` and writes `shim.log` (`shim/server.rs:147,151`). §4 l.180 says "One path", and no client uses the second socket. Remove it or document it.
6. **Low: kill does not keep an agent stopped.** `StopMode::Kill` promises "stays stopped until resumed" (`protocol/daemon.rs:110`). But `send` relaunches any non-running agent, including `Stopped`, `Failed` and `Interrupted` (`agent.rs:924-934`). Sending to an interrupted agent also skips the resume message.

## 3. Gaps

1. **Medium: shim version skew is not implemented.** §5 l.340 promises a check on the shim's reported version. The daemon never sends `status`. The log format already changed once (06a). After an upgrade, unparsable lines are skipped silently (`shim.rs:182,187`), so live agents would look frozen (inference).
2. **Medium: the Pi driver requirements are missing.** These are §6 l.421-426 and §4 l.227 step 5. There is no 8 MiB record cap; the daemon's reader is unbounded. No stderr tail is kept: `stderr.<n>.log` is never read, and `Lifecycle::Exited` carries no reason. There is no `get_state` handshake, and no warning for untested versions (§3 l.155). The likeliest failure in the first real-Pi run is Pi exiting at startup, which would show as a bare `exited`.
3. **Medium: workspace diff and forget, `agents.remove` and log retention are unreachable.** `Jj::diff` and `forget` exist (`workspace.rs:195,211`), but no API, CLI or TUI calls them. DOGFOOD step 8 has the owner forget workspaces by hand, which leaves the registry row `active`. §2 l.94 and §13 l.778 claim "jj create, diff, forget". `AgentRow.diffstat` and `last_activity` are always `None` (`registry.rs:549-551`).
4. **Low: there is no config file, and no ticket owns it.** §5 l.281 and `daemon.rs:47` say "until the config file lands (ticket 08)". Ticket 08 shipped without it. `resume.message` and `logs.retention_days` don't exist.
5. **Low: reconnect and broadcast holes.** Synthetic closes are emitted with `live=false` (`agent.rs:1267`), so subscribers miss them when a harness exits. A `since` older than the ring is a silent gap (`agent.rs:99-107`). A failed connect to a *live* shim on restore marks the agent `Failed` (`agent.rs:527`→`217`). `lost()` stops retrying after 5 s, leaving the agent stuck `running` (`agent.rs:1324-1329`).
6. **Low: intent-ordering windows.** `exited()` acks and clears the stop intent before it persists the lifecycle (`agent.rs:1278-1296`), so a crash there turns a park into `exited`. `resume` clears `last_status_before_interrupt` before writing the message (`agent.rs:964-979`). 06c added a column without bumping `SCHEMA_VERSION` (verified in jj history). Also missing: "Resume all" (§4 l.237), the gap-27 resume fixture, and tests for stop intent across a restart and for uid rejection.

## 4. Design stress

1. **Medium: the "full extent of the durability machinery" claim (§3 l.158) is false now.** Beyond intent rows, the code has a persisted stop intent, `t` tick records, replay gating, reconnect logic, answer tagging, a mkdir writer fence and a five-state persisted lease. Each piece traces to a real race found in review, so the premise held: logs are the truth and there is no ledger. "Small" did not hold. `agent.rs` is 1,371 lines, and the actor has about 20 fields, 6 of them booleans.
2. **Medium: the subscribe machinery has no product consumer.** Cursor `idx`, the ring and reproducible synthetic cursors all serve `events.subscribe`. The TUI polls `agents.list`, `requests.list` and the full `transcript.get` at 4 Hz instead (`demi-tui/src/app.rs:29`; STATUS l.135). The cost of a full snapshot grows with transcript length, so the subscribe path is effectively test-only.
3. **Medium: the daemon knows the Pi wire format.** The actor hard-codes `PiCodec` (`agent.rs:16,162`). It matches Pi command names (`agent.rs:1085-1128`) and uses Pi idle heuristics. The Pi argv is built in the daemon (`attach.rs:90-149`). This bends §3's "only adapters know wire formats" rule. Claude (M4) will force a refactor of the largest file (inference).
4. **Low: "replay is cheap" (§4 l.233) is unmeasured on the daemon side.** The claim rests on S2b's byte copy. The daemon side, JSON decoding plus the codec plus a SQLite write per status change, was never measured, and it now covers all history (2.2).
5. **Low: errors are logged and then ignored.** Registry write failures are only printed (`agent.rs:295,1160,1240`), and the shim drops stdout records whose append fails (`shim/server.rs:205`). A dropped `agent_settled` would wedge the reducer (inference). Disk-full has already happened in this project (STATUS l.87,133), and nothing reaches the user.
6. **Low: the first client's environment and cwd become every agent's.** The client spawns the daemon, so every shim and harness inherits that client's env and cwd, as tmux does. DESIGN doesn't say this.

## 5. Spirit

My area is faithful to the product's intent. There is no agent loop, nothing resumes automatically, the daemon fails closed when a shim is alive, and agents genuinely survive restarts of the daemon and the UI. Three things would surprise the owner:
- a crashed Pi reads as `exited`;
- cleaning up a workspace is manual and leaves the registry stale;
- `demi dispatch` without `--isolated` runs in the owner's own checkout (`lib.rs:343`), while §9 makes `isolated` the default for code-writing work.

Effort went into cursor and subscribe plumbing ahead of any consumer, while basics that are visible during dogfooding are missing: an exit reason, stderr, forget and retention.

## 6. Discussion points for the owner

1. **How should a harness crash be classified (2.1)?** Recommend: a non-zero exit or a signal while mid-turn becomes `interrupted` with a reason. Show the exit code and the stderr tail in the row before the first real-Pi run.
2. **Workspace cleanup for M1 (3.3).** Recommend a minimal `demi forget <agent>` over the existing `Jj::forget` before dogfooding. Otherwise, correct §2 and §13.
3. **History cost (2.2).** Recommend replaying only the live launch and hydrating finished launches lazily on `transcript.get`, plus a minimal retention policy.
4. **Shim versioning (3.1).** Recommend a `status` version check on connect before the next shim protocol change.
5. **Subscribe or poll (4.2).** Either move the TUI onto `events.subscribe` or accept polling and stop adding cursor features. Recommend subscribe in M2, since directors will need push anyway.
6. **Extract the driver before M2 (4.3).** Recommend pulling a harness driver out of `agent.rs` before directors add more state to the actor.

## 7. Doc-only fixes

1. `README.md:12` still says the daemon, CLI, renderer, editor and TUI are "not built yet".
2. §5 l.281: drop "until the config file lands (ticket 08)", and list the `DEMI_ZMX_COMMAND`, `DEMI_BRIDGE_PATH`, `DEMI_RUNTIME_DIR` and `DEMI_RPC_TIMEOUT_MS` overrides.
3. As built, not as written: §3 deps (2.4); §4 Filesystem gains `shim.sock`, `shim.log`, `writer/`, `bridge-v1/`; §5 DDL has `attach_leases` and `stop_intent` but no `deliveries` or `usage`; §5 env sets `DEMI_PARENT_ID` and `DEMI_HEADLESS` to empty strings rather than leaving them absent (`attach.rs:135-147`); §5 API sketch (2.3).
4. §14 gap 11: daemon end-to-end tests and the PTY smoke test now exist.
