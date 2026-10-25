# Demi: status

## 2026-10-25: foundation tickets 14 and 20 recovered and integrated

**State.** Resumed Claude session `53107344-1b55-47c2-8ac5-ad0f17ec3752` after its two implementation agents hit the session limit. Preserved both workspaces' on-disk edits, including ticket 20's changes newer than its old snapshot. Integrated ticket 14 (harness driver) and ticket 20 (TUI density/signal) into `~/code/demi`, keeping the owner's display-only hydration clarification for ticket 17. `demi-reset` had already been removed during consolidation; a compatibility symlink now points it at `demi`.

- **14:** `demi-adapters::driver::{Harness, Driver}` is the daemon seam; Pi launch arguments, bridge installation, idle/receipt gating, hydration response handling and session-drift settlement live in `PiHarness`/`PiDriver`. Existing integration tests are unchanged. Independent adversarial and fake-harness user-journey reviews are clean.
- **20:** no transcript separator rows; expandable one-row thinking; terminal-default backgrounds and ANSI-palette highlighting; naturally sorted tree rows with activity, context, cost and question badges; BEL on new questions; modal help; no `0`/`$` editor aliases. Independent reviews reproduced three P2 traps: help clicks reached hidden panes, metadata hid worker identity, and inbox help intercepted pending Helix replacement. All are fixed with regressions, including descriptive common-prefix names at 92/100/120 columns. Final adversarial and actual fake-socket PTY re-review is clean.

**Integrated evidence (Linux x86_64, rustc 1.96.1).** `cargo fmt --all -- --check`, `cargo clippy --offline --workspace --all-targets --locked -- -D warnings`, and `cargo test --offline --workspace --locked` pass: **287 tests, 0 failed, 0 ignored**, including 11 TUI PTYs. In `bridge/`, generated types are current, `npm test` passes 3/3, and `npm run typecheck` passes against the installed Pi 1.2.0 API types. Missing pinned TypeScript dev tools were installed from the existing npm cache only (`npm ci --offline --ignore-scripts --legacy-peer-deps`); no dependency or lockfile changes. Journey reviews exercised dispatch, questions, interrupt, park/relaunch, attach and restart using fake Pi/zmx and disposable state. Verified leftover fake processes were terminated.

**Limits.** No real Pi/provider/zmx or Mac run. Palette assertions and captured ANSI output verify terminal defaults and avoid fixed RGB; they do not prove contrast on a real light terminal. That visual check remains in DOGFOOD. Full-transcript polling and the other foundation gaps remain; tickets 15–19 are not implemented by this recovery.

**Next action.** Ticket 15 (live-only restart replay, lazy paged history, retention and removal), then ticket 16's log-backed push/TUI subscription. Tickets 17–19 are also unblocked by 14; coordinate their overlapping daemon/API paths. Owner Linux dogfood and the real-Mac run (13, Mac last) remain after the foundation.

## 2026-10-24: M1 started

**State.** The design reset is committed (`wuonwyvz`). M1 is under way in [docs/M1.md](docs/M1.md). Done: tickets 01–12 (below); ticket 13 is the owner's runs. Earlier entries: tickets 03 (`demi-shim`), 04 (fake Pi harness), 05 (Pi codec), 06 (`demid` core) and 07 (jj workspaces), and tickets 01 (workspace, toolchain 1.96.1, Linux and macOS CI lane) and 02 (`demi-protocol` on pinned `agent-client-protocol-schema =1.12.0`, JSON Schema snapshot at `schema/demi-protocol.schema.json`).

**Evidence (2026-10-24, Linux x86_64, rustc 1.96.1).** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --workspace --locked` pass: 8 protocol tests covering exact wire shapes for lifecycle and rate-limit stops, an ACP tool call with a diff, `_meta.demi` origin, `DemiMeta` merge/clear/malformed reads, a Pi select dialog as a form elicitation, a permission request and cancel, cache-hit ratio, and the schema snapshot. Spikes are excluded from the root workspace and still resolve on their own. The macOS CI lane has never run (no remote configured).

**Ticket 03 (`demi-shim`).** Ported S2b into a library crate (`lib`, `log`, `server`, `fsutil`) plus a test binary; `demi shim` will call `demi_shim::main` from ticket 08. `unsafe` is denied workspace-wide and allowed only at the three syscall sites (fork, SIGHUP ignore, `pre_exec`). One fix over the spike: a failed log write no longer advances `seq`. Tests: 3 unit tests (argument parsing; log append, locate across the sparse index, torn-tail repair, stop) and 10 integration tests ported from S2b's `test.mjs`, using POSIX `sh` children instead of Node. They cover the readiness line, echo round trip, close_stdin → exit event → atomic `exit.1.json` → `ack_exit` cleanup, draining with no client and replay from any seq with clamping, `setsid` session and own-process-group checks, 0700/0600 modes, flock refusal of a second shim, client eviction, LF and bad-JSON rejection, a byte-exact 2 MiB record and raw U+2028/U+2029, group SIGTERM reaching a grandchild, kill -9 of the shim (child gets EOF, no exit file, stale socket, relaunch repairs a torn tail and continues seq), linger timeout, unterminated final line, long agent dir, and refusal of a >103-byte socket path and a group-readable runtime dir. 25 consecutive runs passed after fixing a test-client race (records arriving before a reply were dropped). `cargo check --workspace --all-targets` passes for `aarch64-apple-darwin` and `x86_64-apple-darwin`; no `cfg(target_os)`. Not covered, as in S2b: rejecting a peer with a different uid.

**Ticket 05 (Pi codec).** `demi-adapters` with `pi::PiCodec`, a pure reducer: stdout records → `AgentEvent`s (ACP message/thought chunks, tool calls with kinds, titles, locations and edit/write diffs, compaction, notices, session info) plus correlated command responses; `AgentCommand` → stdin lines. Pi dialogs become ACP form elicitations with one `answer` property (select → enum, confirm → boolean, input → string, editor → string with `multiline`); responses are validated against the open dialog. Interrupt encodes cancel-every-open-dialog, `clear_queue`, `abort`. An assistant `stopReason:"error"` is held until `agent_settled`, so an abort reads as `idle (interrupted)` and a real failure as an error notice. Status changes are de-duplicated. `tools.rs` keeps the DESIGN §6 classification as data and unwraps the owner's `mcp` proxy. The five S3 recordings moved to `fixtures/pi/`; every recorded record decodes to a known type (no `Raw`), and snapshots live in `crates/demi-adapters/tests/snapshots/pi/`. Tests: 2 classifier unit tests, 9 codec tests (dialogs and answers, bad answers, interrupt order, send modes, abort vs failure, edit diffs and status de-duplication, stats → usage, rejected commands, five malformed inputs, notify/status/widget) and the fixture snapshot test. The protocol gained `_meta.demi.toolKind` (delegate, todo, mcp, question) and `timeoutMs`; DESIGN §6 now notes Pi's optional dialog `timeout`, which it previously denied. Not yet covered: thinking and compaction records (none in the fixtures; mapped from Pi's docs only), images, and `get_messages` hydration (ticket 06).

**Ticket 04 (fake Pi harness).** `demi-fake-pi` (crate `demi-fake`, test-only) speaks Pi RPC with S3's semantics. Busy `prompt` without `streamingBehavior` is rejected; steer/followUp prompts and idle `steer`/`follow_up` only queue, and steering runs before follow-ups inside one run. `abort` ends the run with `stopReason:"error"`/"This operation was aborted" and `agent_settled{aborted:true}`, leaving follow-ups queued, and does not cancel an open dialog. `clear_queue` returns the cleared texts. Dialogs support optional timeouts; replies to unknown ids are ignored. The session file is written after the first user message. It also handles `get_state`, `get_session_stats`, `get_messages` and `compact`, rejects unknown commands and bad JSON like Pi, and exits 0 on stdin EOF even with a dialog open. Turns come from `$DEMI_FAKE_SCRIPT` JSONL or an inline `fake:{…}` prompt, and otherwise echo the prompt. 7 tests drive it over pipes, and every record it prints decodes through `PiCodec` without a `Raw` fallback; 15/15 repeated runs passed.

**Ticket 07 (jj workspaces).** `demi_daemon::workspace`: `plan` (pure: path `<root>/<repo-name>-<fnv hash of repo path>/<id>`, name `demi-<id>`, base `trunk()` unless given), then `Jj::create`, which resolves the base to exactly one commit, pinning the diff base, and runs `workspace add`, with `--colocate` when the repo has a `.git`. Also `diff`/`diffstat` (run inside the agent workspace so unsnapshotted edits count; headers vs hunk content parsed correctly) and `forget` (checks ownership and that the path is under the workspaces root *before* running jj; deletes only then). Every jj call passes `snapshot.auto-update-stale=false`; queries against the owner's repo add `--ignore-working-copy`. 3 unit tests and 3 integration tests on disposable repos (isolated HOME, JJ_CONFIG and git config) cover the colocated lifecycle (real git worktree listed, then removed by forget), diffstat of unsnapshotted edits, the owner's checkout left untouched, default `trunk()` base, plain non-colocated repos, not-a-repo, bad and ambiguous bases, a duplicate workspace name, and both deletion refusals. CI now installs jj 0.46.0 from its release tarball (unverified until CI first runs). Stale handling and the git fallback stay in M3.

**Independent review of tickets 01–05 (2026-10-24).** A read-only reviewer (Opus) went over the four M1 commits and reported 9 findings, all fixed in a follow-up revision:
- **Codec:**
  - a retried provider error was reported as a failed turn; it is now cleared on `auto_retry_start` and overflow-retry compaction, and exhausted retries now post an error notice;
  - unfinished tool calls are now marked failed when a run settles, and `finish()` closes tools and expires dialogs when the harness dies;
  - `encode` now returns `Encoded { lines, events }`, emitting `InteractionClose` (cancelled on interrupt, answered on respond) and the status change back to tool;
  - edit/write diff paths are now absolute;
  - message ids carry the launch number (`L<n>m<k>`).
- **Shim:**
  - stdin writes moved to a dedicated writer task, so evicting a client mid-write can no longer tear a line; a new regression test fails on the old code and passes now;
  - a failed log write truncates its partial bytes;
  - accept errors back off for 100 ms;
  - `--launch` is now `u32`, to match `Cursor`.
- **Fake harness:**
  - `abort` now replies only after `agent_settled`, never while a dialog blocks;
  - `compact` replies after `compaction_end` with the result;
  - busy steering lands after the current tool batch, preempting the scripted reply;
  - aborted messages keep their partial text and get a `message_start`;
  - any unknown `streamingBehavior` counts as steer;
  - `\r` is no longer stripped.

Known and documented, not fixed: a group signal could reach a reused pgid after the whole group has exited. After the fixes: fmt, strict Clippy and 51/51 tests pass on rustc 1.96.1, and 10/10 repeated shim and fake runs passed.

**Toolchain finding.** The owner's shell exports `RUSTUP_TOOLCHAIN=1.99.0`, which overrides `rust-toolchain.toml`. Earlier checks in this session therefore ran on rustc 1.99. All checks above were rerun with `RUSTUP_TOOLCHAIN=1.96.1`: fmt, strict Clippy, and 33/33 tests (40/40 after ticket 04), with 10/10 repeated shim runs. Run validation with `RUSTUP_TOOLCHAIN=1.96.1` (or unset it). CI is unaffected.

**Limitations.** An unknown ACP `sessionUpdate` tag fails decoding of the whole event, so clients must match the daemon's protocol version (`hello` checks it). The daemon API beyond `hello` arrives with ticket 06. The exported schema is 139 KB, mostly ACP.

**Fixtures approved (2026-10-24).** The owner approved committing the recorded Pi and Claude sessions (Q26); all 18 are already in the tree (5 Pi in `fixtures/pi/`, 13 Claude in `spikes/s4-claude-live/fixtures/`).

**Design review against tickets 01–07 (2026-10-24).** All design docs were checked against the code. Nothing found argues against the direction: the pure-reducer codec decoded every recorded Pi record with no `Raw` fallback; ACP's schema types needed only five `_meta.demi` fields; colocated jj workspaces work as specified; the shim port held. Findings, folded into DESIGN:
- **Changes the ticket 06 plan.**
  - Daemon restart must replay each live launch's log **from seq 1**, not from `last_seq + 1`: open dialogs, open tool calls, message ids and the held assistant error exist only in the codec's state (§4).
  - Pi has no "dialog closed" event, so answers and cancels exist only on the stdin side. Recommended and adopted: the shim also logs the stdin lines it writes, giving one ordered log of both directions (§4 Log). This supersedes the earlier idea of a separate `daemon_events` table, which couldn't order an answer against stdout records.
  - The shim log has no timestamps, so a replay would re-stamp old events with the replay time. Records get a receive time (`<seq>\t<dir>\t<unix ms>\t<line>`).
  - `Cursor` needs an `idx`, because one record can decode to several events (§5).
  - Pi dialog `timeout`s resolve silently inside Pi; demid must expire them at the deadline, or the inbox keeps a dead request (§7).
- **New gaps (§14).** 28: no rule yet for when an agent counts as rate-limited (Q9). 29: MCP `inherit` for a Pi director needs a readback from the owner's `mcp` extension that Q12 allows. 30: default base for a subagent spawned from inside a workspace (new Q38).
- **Stale text fixed.**
  - §3 crate table.
  - §5 `SpawnSpec`: dropped `mcp_snapshot` (superseded by Q12's `--mcp` flag) and `permission_mode` (Q17: always auto).
  - §5 `AgentRow`, and the undefined send mode `new`.
  - §6 adapter trait sketch, now matching `PiCodec` and `AgentCommand`.
  - §7: summarizes the implemented vocabulary, and removes `answerable_by`, which contradicted Q35.
  - §8 "MCP snapshot" env.
  - §9: the pinned base commit, when `--colocate` applies, and diffs run inside the workspace.
  - §14 gap 11.
  - REFERENCE's ACP-crate and highlighting rows.
  - README status.

**Round 5 (2026-10-24).** The owner answered every open question and every §14 gap that needed a decision: Q38, Q15, Q16, Q18 (remote hosts become M5), Q19 (never adopt), Q20, Q21, Q22, and gaps 3, 13, 14, 17 (M4 live recording pre-authorized), 20, 24, 28 and 29. All are folded into DESIGN and listed in OPEN-QUESTIONS. Q22: the four `mvp-*` jj workspaces were forgotten (directories left on disk); abandoning `wzoqpvnp` was not done because it is the reset's parent; the owner then chose to keep it (Q22a).

**Ticket 06 (`demid` core), 2026-10-24.** Two revisions.
- **06a, the log both ways.** The shim logs every stdin line it writes as well as stdout, and stamps every record with its receive time (`<seq>\t<o|i>\t<unix ms>\t<line>`); a `write` reply carries its input record's seq. The Pi codec now changes state only while decoding the log: `encode` builds lines and allocates ids, and `decode_input` applies answers, cancels and the id counter. Dialogs with a Pi `timeout` expire at their deadline (`expire`, `next_deadline`). Request ids carry the launch (`<agent>/L<n>/<native>`), because Pi dialog ids are only unique per process. `Cursor` gained `idx`. The S3 fixture snapshots now feed stdin records too, so the recorded dialogs close as answered or cancelled; before, they stayed open forever. A new codec test shows that replaying a log through a fresh codec yields exactly the live events.
- **06b, the daemon.**
  - `demi-daemon`: paths (etcetera, XDG on both OSes), the rusqlite registry (an unknown schema version is renamed aside), the shim client, one actor per agent, and the JSON-RPC server with a peer-uid check and `hello` first.
  - The lifetime lock (a second daemon fails at once).
  - Spawn: the row first, then the isolated jj workspace when asked (intent row before `jj workspace add`), then the shim launch and the task.
  - Restart reconcile: live shims are replayed from seq 1; dead ones become `exited` or `interrupted`.
  - Park, and send-relaunch onto the same Pi session; kill; resume with the resume message for agents cut off mid-turn; `requests.respond`, where the first answer wins.
  - `demi-protocol` gained the transcript reducer (`Transcript`) and the daemon API types; `demi-fake` became lib + bin; new test-only crate `demi-it`.
- **Evidence (Linux x86_64, rustc 1.96.1).** fmt and strict Clippy clean; `cargo test --workspace --locked`: 69 tests pass. Of these, the 7 `demi-it` end-to-end tests run the real daemon, shim and fake Pi as separate processes under a temporary HOME and runtime dir. They cover:
  - spawn, stats and subscribe-since-cursor;
  - `kill -9` of demid mid-turn, replayed with one merged reply and no duplicate events;
  - a request that survives two daemon restarts, is answered, refuses a second answer and isn't reopened;
  - Pi dialog timeout expiry;
  - park, then send relaunching onto the same session file;
  - demid and shim both killed → `interrupted`, not resumed by itself, then `resume` sending the resume message;
  - a second daemon refused; `hello` first and protocol-version checks; 0600/0700 modes.

  10/10 repeated runs of the shim, fake and daemon tests passed, and no processes were left behind. `cargo check --target aarch64-apple-darwin` passes for every crate except those depending on rusqlite: bundled SQLite's C can't cross-compile from Linux without an Apple toolchain (the macOS CI lane builds natively).
- **Not done (follow-ups in M1.md):** subscribe replay beyond the 10k-event ring; transcript paging; `agents.remove/compact/configure/commands`, `workspaces.*`, `profiles.list`; limits and queueing (M2); notifications; a test rejecting a different-uid peer.
- **Environment note.** `/tmp` here is a nearly full tmpfs. About 6 GB is old leftovers from earlier Demi work, mostly 10,925 `demi-shell*` entries from the legacy test suite and several old `*-target` build directories. The SQLite build failed with "Disk quota exceeded" until builds and tests ran with `TMPDIR` set to the job directory. The owner then had them cleared (2026-10-24): 14,836 own entries removed, in-use entries kept; `/tmp` went from 6.2 GB to 12 MB used.

**Ticket 08 (CLI and daemon auto-start), 2026-10-24.** New crate `demi`, a library plus a thin `demi` binary.
- **Multicall:** `demi shim …` runs before anything else, because the shim forks. `demi daemon` runs the daemon in the foreground.
- **Commands:** `dispatch` (`--cwd`, `--isolated`, `--base`, `--name`, `--model`), `ls [--json]`, `send [--steer|--follow-up]`, `interrupt`, `stop [--kill]`, `resume`, `show`, `inbox`, `answer <request> <value>|--cancel`, and `daemon status|stop|restart`. `attach` reports that it arrives with ticket 12. Agents are named by `w<n>` or an id prefix.
- **Auto-start:** the first command starts the daemon under `start.lock`. The daemon `setsid`s itself and logs to `<state>/demid.log`.
- **Design fix:** DESIGN §5 had the client take the daemon's own lifetime lock before starting it, which would deadlock the daemon, so the client now uses a separate `start.lock`.
- **Protocol:** `daemon.shutdown` is now accepted before `hello`, so a restart works across protocol versions.
- **Tests:** `demi-it` now wraps the real `demi` entry point plus `fake-pi`. 6 new CLI tests cover:
  - auto-start, then dispatch, send, show and ls;
  - six concurrent first commands starting exactly one daemon;
  - inbox and answer (a wrong option refused), then park and send-relaunch;
  - an isolated dispatch landing in a colocated jj workspace under the data dir;
  - `daemon restart` mid-turn and `daemon stop` leaving the agent running, with a fresh daemon finding it again;
  - attach not yet available.
- **Evidence:** 75 tests pass; fmt and strict Clippy clean.

**Independent review of 06a/06b (2026-10-24).** A read-only Opus reviewer reported 9 findings. All are fixed in revision 06c except the last item of #9, which is documented.
1. **Replay could turn an answered request into "expired".** After a restart, the dialog timer raced the replayed answer. Expiry now comes only from log times: when a deadline passes with no record, demid asks the shim for a `tick`, a new empty record of direction `t` with its own seq and time. Timers wait until replay has caught up, and `close_request` only closes requests that are still open.
2. **Synthetic expiry got cursors that replay couldn't reproduce.** Fixed by the same `tick` mechanism. New test: a timed-out dialog plus an answered one, restarted twice past the deadline; the replayed event stream equals the live one, cursors included.
3. **A failed launch blocked every later one.** The launch number is now claimed, and the fixed socket path recorded, before any external work. A shim that starts but can't be reached is killed, and the launch records an exit error. New test: a relaunch that fails because its cwd is gone, then a successful one.
4. **Commands were handled against half-replayed codec state.** Commands now wait until the replay has caught up.
5. **A lost connection dropped the end of the log or orphaned a live shim.** Now a live shim is retried for 5 s and never declared interrupted. A dead one has the rest of its log read before the launch is finished, and its exit file is recorded. Reconcile reattaches any agent whose shim is alive, whatever its lifecycle; `launch` refuses while an old shim lives, so a resume can't start a second Pi on the same session.
6. **Stop intent lived only in memory.** It is now persisted (`agents.stop_intent`), restored after a restart, and used to label the exit as parked or stopped. A kill now overrides a park in progress.
7. **A refused answer stayed "answered" forever.** Shim replies are now matched to requests in order, so a refused write un-answers its request.
8. **Startup edge cases.** The socket is recorded before spawn. An agent that never launched is marked failed, along with any workspace still `creating`.
9. **Resource use.**
   - A subscriber's outbox is bounded: a client that falls behind gets `lagged` and is dropped.
   - Requests on one connection run concurrently.
   - Replayed history goes only to the ring, not the broadcast.
   - Log files are read off the async threads.
   - Not changed: registry calls stay on the async threads; they are short, single-row queries.

No regression tests for #4, #6, #7 or #8; those fixes are argued, not tested. **Evidence:** 77 tests pass; fmt and strict Clippy clean; 10/10 repeated runs of the shim, daemon and CLI tests; no leftover processes.

**`/tmp` cleared (owner, 2026-10-24).** 14,836 of the owner's own entries were removed; entries a running process had open, and the tmux, zellij, ssh and tsx sockets, were kept. `/tmp` went from 6.2 GB to 12 MB used.

**Ticket 09 (`demi-render`), 2026-10-24.** S5b's library is now `crates/demi-render`, pinned to the S5b crates with pure-Rust `fancy` highlighting only (Q32), `tui-markdown` as the only markdown renderer (Q33), and Mermaid always on. It has no terminal backend and no async runtime.
- **ACP input:** the new `acp.rs` is the only module that knows ACP shapes. It maps transcript entries to render items: messages, thoughts, tool calls (name and params split from the adapter's one-line title; Demi's extra tool kinds from `_meta.demi`; diffs; execute output), plans, notices and compaction markers.
- **Updates:** `TranscriptView::from_entries` and `sync(entries)` keep item ids stable and bump only the revisions of entries that changed.
- **Tests:** S5b's 17 regressions and the unit test are ported unchanged. 3 new tests render the five recorded Pi sessions, as normalized by the codec and folded by the transcript reducer, at widths 0–120: every row fits, every collapsed tool is one row, the 80-column text goldens match, and `sync` re-renders only the changed entry.
- **Build:** the highlighter and its regex engines are optimized in dev builds, which cut the regression run from 47 s to 11 s.
- **Fake-harness fidelity fix found on the way:** the golden showed that real Pi answers a prompt and an idle-queued steer with one reply, to the steer, in one turn. REFERENCE said each got its own reply, and the fake did that. Both are corrected, and a fake test now asserts the recorded behaviour.
- **Evidence:** 98 tests pass; fmt and strict Clippy clean; `cargo check -p demi-render --target aarch64-apple-darwin` passes.
- **Not done:** listing the grammars two-face excludes, and pre-warming grammars off the UI thread (gap 24; that belongs to the TUI, ticket 11). End-to-end performance budgets are still unset.

**Tickets 10–12, 2026-10-24/25 (finished by a Pi session, then this one).** A Pi session picked up ticket 10 from this session's transcript and delegated tickets 10, 11 and 12 in isolated jj workspaces. Each ticket got an independent adversarial review. A full disk interrupted Pi during the fix round; this session finished it (below).
- **10 · `demi-editor`.** A Helix 25.07.1 command layer on `helix-core`/`helix-stdx` (tag pinned in `Cargo.lock`). All 63 S6 cases are kept; the five ignored Pi-spec cases are rewritten to real Helix behaviour, with sources, in `crates/demi-editor/DIVERGENCES.md`. The review found six bugs (rows below the cursor not painted, a CR boundary panic, no-op commands eating undo, redo restoring the wrong selection, a cursor beyond the sentinel, invisible secondary cursors); all are fixed with regressions and were rechecked.
- **11 · TUI (`demi-tui`).** The default `demi` command (also `demi tui`). Agent tree, focused transcript via `demi-render`, stats header, Helix input (Enter `auto`, Alt+Enter follow-up), Ctrl+C interrupt, and inbox forms (select, confirm, input, editor, permission options). `$EDITOR` and clipboard run behind a host boundary; terminal modes are restored on exit, suspend and panic. Grammars are pre-warmed off the UI thread. Daemon RPC runs on a host worker thread. The transcript is polled as full snapshots (at most 4/s); there is no push subscription yet. Limits are in `crates/demi-tui/README.md`.
- **12 · Attach.** Lease states (`releasing`, `attached`, `resuming`, `completed`, `failed`) persisted before any external step; waits for idle by default (`--force` interrupts); the RPC shim drains and exits before zmx starts; a private `ZMX_DIR` with `ZMX_SESSION` removed; an atomic-mkdir writer fence shared by RPC and interactive launches; exit watching by bounded `zmx list` probes; session-drift settlement from the bridge's trace; `get_messages` re-hydration; restart recovery for every state. `bridge/` is the TypeScript session-trace hook, embedded in the binary, installed under Demi's state dir and loaded with `--extension` on every Pi launch; its types are generated from the Rust schema. `demi attach <agent> [--force]` and the TUI attach key share one flow. Contract and limits: `crates/demi-daemon/ATTACH.md`.

**Review fix round (2026-10-25).** Pi's two reviews found 3 P1 and 9 P2/P3 TUI issues and 1 P1 and 2 P2 attach issues; its fix agents were cut off by the full disk, leaving three partial commits that failed fmt, Clippy, a compile and one test. Three agents finished them in separate jj workspaces:
- **TUI:** literal, atomic bracketed paste (`Editor::paste`, Helix-style insert before the selection, one undo step); inbox drafts bound to the request id; RPC and daemon start off the UI thread, drafts cleared only on confirmed success, never retried; inbox Ctrl+C targets the request's agent; brackets are literal in text forms and Ctrl+X cancels; editor-ignored keys fall through to the host keymap; per-transcript tail-follow; no screen clear after leaving the alternate screen; redraw only on change, a layout memo in `TranscriptView`, and a fix for stale cached lines after a shorter re-hydration; tree and narrow-switcher scrolling. A real bug found by fixing the failing PTY test: ratatui's `Terminal::clear()` queries the cursor position and could stall or kill the TUI after `$EDITOR`/attach; replaced with a direct repaint. The PTY harness now keeps a small screen model instead of searching raw bytes.
- **Attach:** a prompt is released only by its own correlated reply, and idle only by a `get_state` sent after all receipts (Pi handles RPC commands concurrently; checked against Pi 1.2.0's source); restart after an attach replays the logged hydration snapshot in place instead of fetching a new one mid-stream; settlement picks the latest saved trace entry and skips unsaved `/new`.
- **Client:** 30 s read/write deadlines (`DEMI_RPC_TIMEOUT_MS` override); a timed-out connection is closed so a late reply can't match the next request; `attach.begin` waits up to 24 h and is never retried; `start.lock` is polled for at most 10 s, an already-running daemon is never killed.
- Every fix has a regression test that fails without it (verified by reverting for the attach fixes).

**Workspace consolidation and build (2026-10-25, owner request).** The `reset` workspace was folded into the main folder (`~/code/demi`) and the recovery workspaces forgotten and deleted; `wzoqpvnp` is kept. `target/` dirs were deleted; `~/code/demi` went from 59G to under 1G. The dev profile now uses `debug = "line-tables-only"`. A shared `target-dir` across jj workspaces was tried and dropped: Cargo reused another workspace's compiled crate when the local source was older (reproduced: workspace B's binary printed A's output), so parallel workspaces got wrong test results. Each workspace now builds into its own `target/`.

**Evidence (2026-10-25, Linux x86_64, rustc 1.96.1, clean target).** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --workspace --locked` pass: 265 tests, 0 failed, 0 ignored. `npm test` in `bridge/` passes (generated types current, 3 hook tests). The Apple cross-check now fails for crates using rusqlite or `tree-house-bindings` (C code; Linux `cc` can't target Darwin); `demi-render` still passes it.

**Still not done in M1.** No real Pi, zmx or Mac run yet (ticket 13). No push subscription in the TUI; no transcript paging; desktop notifications; configurable keymap/theme; multi-property and multi-select inbox forms; end-to-end performance budgets. A prompt that never gets its reply keeps the attach lease (by design, fail-closed). `connect()` on the daemon socket has no deadline.
Found missing or unreachable by the M1 design audit (2026-10-25, [docs/audit-m1/](docs/audit-m1/)):
- **Workspaces:** `Jj::diff`, `diffstat` and `forget` have no API, CLI or TUI caller (`workspaces.*` unserved); `AgentRow.diffstat` and `last_activity` are always empty; nothing snapshots agent workspaces, so `jj diff -r demi-<id>@` from the owner's repo is empty until a jj command runs inside the workspace; a `trunk()` that resolves to root is accepted, giving empty workspaces; a daemon crash after `jj workspace add` leaks the workspace; the registry `owned` flag is never read; no not-a-repo badge; Q38's nested base and the git fallback are not built.
- **Lifecycle:** no `agents.remove` (names and rows stay forever), no log retention, no config file (no ticket owns it), no shim version check, no "Resume all", no TUI stop/park/resume.
- **Harness crash:** a crashed Pi reads `exited`, not `interrupted`, with no reason shown and no resume message; `stderr.<n>.log` is never read; no 8 MiB record cap, huge `agent_end` skip, `get_state` handshake or untested-version warning. Failure reasons appear only in `ls --json` and `demid.log`.
- **Restart:** every launch of every agent replays into memory on restart; `send` relaunches killed (`stopped`) agents and skips the resume message for `interrupted` ones; a `since` older than the 10k ring is a silent gap; synthetic closes on harness exit aren't broadcast; a failed connect to a live shim marks the agent `failed`, and `lost()` gives up after 5 s leaving it `running`; registry write failures are only logged; `exited()` clears the stop intent before persisting the lifecycle and `resume` clears `last_status_before_interrupt` before writing the message (crash windows); 06c added `stop_intent` without bumping `SCHEMA_VERSION`.
- **Interrupt:** the `clear_queue` reply is never read, so queued steers and follow-ups are dropped (Default V says they return to the input box); `--force` attach drops them too.
- **Attach:** no live transcript while attached (frozen until exit); post-attach hydration uses `get_messages`, which loses pre-compaction history with no marker; a daemon restart during a default wait closes stdin on a busy agent and ends its turn as `parked`; `attach.end` reports cached state (up to 250 ms stale); no in-product way out of a stuck lease; `Origin` has no producer.
- **TUI:** polls full transcripts at 4 Hz (43–70% of a core idle on 200–400-entry transcripts); tree rows show no context, cost or activity, and idle agents read "running"; header thinking/diffstat are "—"; no bell or notification on questions; dark-only palette; help is one status line; `g` chords, most leader keys, the diff overlay, spawn form and command palette are missing; `StreamingMarkdown` is test-only; yank is arboard-only.
- **Tests:** ticket 09's regressions run on model types, not ACP; ACP render coverage is the five Pi fixtures (only `bash` and `ask_user_question`, no thinking or compaction); no gap-27 resume fixture; no tests for stop intent across a restart or uid rejection; the bridge has never run inside real Pi; the fake drains busy steers all at once.
- **Spec fields:** `SpawnSpec.profile`, `.mcp` and `.limits` are accepted and ignored; `demi dispatch` without `--isolated` runs in the caller's checkout; agents can already call `demi dispatch` unparented and without depth limits; `demi answer` needs the full request id and exact option label.

**Second review (2026-10-25).** An independent Opus reviewer confirmed all 15 findings fixed and found 1 P2 and 4 P3, all fixed with regressions:
- **P2:** a pending attach blocked the TUI's single host worker (stale UI, Ctrl+C dropped). Host actions now run as jobs on their own thread and connection; polling and the inbox keep working; Ctrl+C interrupts the turn the attach waits for (demid now accepts `agents.interrupt` during the default wait); the status line says so. `q` during the wait quits and explains the retained `releasing` lease.
- **P3:**
  - paste now follows Helix's `paste_bracketed_value` (line endings normalized to LF; Select exits to Normal; Normal pastes before the selection, linewise at line start, and selects the text);
  - no `get_state` polling while a prompt awaits its receipt;
  - the TUI shows the `attach.end` outcome, sharing the CLI's attach code;
  - timing-sensitive test bounds were loosened or replaced with event waits.
- **Evidence:** fmt, strict Clippy and 270 tests pass (0 failed, 0 ignored); the attach and TUI test files passed 3/3 runs, `tui.rs` 20/20.

**Ticket 13 prep.** [docs/DOGFOOD.md](docs/DOGFOOD.md) is the owner's step-by-step guide for the Linux run and the Mac check, with a log table.

**Design audit (2026-10-25).** Five Opus xhigh auditors compared the docs with the implementation; reports in [docs/audit-m1/](docs/audit-m1/). The design held (ACP vocabulary, pure codec, logs as truth, shim, renderer, crate rules); the drift is a polling TUI, durability machinery well past "small", Pi knowledge in the daemon, unreachable workspace operations, and user-journey traps in DOGFOOD (fixed in the doc). Doc-only corrections applied ("M1 as built" and "Under review" notes). The owner's Round 6 answers turn the rest into a foundation phase, tickets 14–20 in [docs/M1.md](docs/M1.md).

**Next action (superseded by the recovery entry above).** Foundation tickets 14 and 20 are now integrated and reviewed; continue with 15–19. The owner's dogfood run and the Mac check (ticket 13) come after the foundation, not before.

## Earlier: design/research reconciliation


**State.** Design and research only. The owner confirmed the Rust/dispatcher direction and answered Q23–Q31 and Round 3 (Q9, Q10, Q12, Q14, Q17, Q32–Q34) in chat; this is not blanket approval of the detailed design. No product implementation, M1 tickets, product Cargo workspace/root toolchain/lockfile, bridge implementation, or CI exists. Current design is in [DESIGN.md](docs/DESIGN.md); evidence and limitations in [REFERENCE.md](docs/REFERENCE.md); owner decisions and remaining questions in [OPEN-QUESTIONS.md](docs/OPEN-QUESTIONS.md).

**Spike evidence** (throwaway; findings only, not product features):

| Spike | Outcome / current status |
|---|---|
| S1 render (TS) | Pi-coupled experiment; retained as visual reference only. |
| S2 shim (Node) | Pattern/oracle; superseded by native Rust spike. |
| S2b/S2c native shim | 43/43 checks, 1.5 MB idle RSS, 577 KB binary, no `cfg(target_os)`, Apple targets type-check. S2c confirmed systemd cgroup teardown risk; owner accepts it and chose no Linux-only wrapper. |
| S3 Pi live | Attach/handoff, RPC, dialogs and zmx behavior recorded. Five scrubbed fixtures; retention is conditional and owner final pre-commit review remains outstanding (since approved, 2026-10-24, above). |
| S4 Claude live | Headless control findings recorded; 255 MiB idle RSS. Thirteen scrubbed fixtures; retention is conditional and owner final pre-commit review remains outstanding (since approved, 2026-10-24, above). Owner chose to leave the spike's trust entry/transcripts in place; no cleanup was done here. |
| S5 render (Rust) | Historical Codex extraction/visual baseline only. Vendoring was rejected by the owner; do not treat S5's old recommendation as current. Original evidence is unchanged. |
| S5b pinned render crates | Report and survey integrated from [RESULT](spikes/s5b-render-pinned/RESULT.md) and [SURVEY](spikes/s5b-render-pinned/SURVEY.md). Dense one-line tools and click/Enter expansion follow the owner's direction; the exact stack and hit-map/cache API are proposals. `tui-markdown` accepted (Q33); highlighting uses pure-Rust `fancy` (Q32), not the spike's Onig recommendation. |
| S6 editor | 58 pass (17 ported owner cases, 33 README behaviors, 8 Helix extras); five conflicting Pi-spec cases are ignored. This does not prove all Pi extension behaviors match Helix. Helix is authoritative; M1 must record/rewrite divergences. |

**Validation (2026-10-24, round-2 post-fix).** `scripts/validate.sh` exits 0: formatting, strict Clippy for both engines with Mermaid, and 18/18 tests (17 integration + 1 unit) in each of four engine/Mermaid configurations. Regressions cover container-free reference serialization/first-definition precedence, escaped labels/URLs/titles, wide Indic graphemes across styles, 1/9-byte streams, fixture widths 0..100 and mouse hit maps. Both new failure regressions exited 101 before the fixes (`evidence/round2-before.txt`). Both release measurements/PTY smokes and default snapshots exit 0 under temporary HOME with Cargo offline. Coordinator independently reran the final matrix and default release PTY successfully. Fresh-context Sol xhigh review finished **CLEAN** after 3 reviews and 2 fix rounds (the selector found no distinct same-tier model). Target: completed S5b directory plus the four current design/status docs and fixture-review marker, against the pre-recovery file snapshot—not the inherited reset's legacy deletions. Sanitized validation/review evidence: `spikes/s5b-render-pinned/evidence/{validation,review}.txt`. Product-wide Cargo/bridge checks do not apply yet.

**S5b measurement evidence.** Fresh post-fix Linux x86_64 measurements used rustc 1.96.1, 4 logical CPUs, one empty target directory and one release-build sample per engine, warm registry/toolchain cache, default Cargo parallelism, no sccache, and a stripped full demo binary. Onig+merman: 104.951 s / 10,015,136 bytes / 163 normal and 171 normal+build host packages. Fancy+merman: 107.865 s / 11,471,168 bytes / 166 and 170 packages. Owned nonblank/non-`//` LOC: 949 library (1,043 physical), 575 demo/fixture (595 physical), 451 tests (484 physical), per `scripts/loc.py`/`evidence/loc.json`; standalone example/scripts excluded as before. These are prototype build/size numbers, not a controlled comparison with historical S5 (rustc 1.99), nor a first-paint guarantee. Full method and highlighting trade-offs: [REFERENCE](docs/REFERENCE.md#s5b-pinned-render-crates) and [survey](spikes/s5b-render-pinned/SURVEY.md).

**Limitations.** S5b re-renders the full markdown document and tracks a conservative stable prefix; it has no tail-only cache. Final equality with one-shot output applies only to tested fixtures/regressions; cross-fence footnote numbering remains a limitation. No `<50 ms` first-paint guarantee was measured. Both `onig` and pure-Rust `fancy` work; the former has a C build cost, while the latter has grammar exclusions. macOS, sleep/wake, kitty graphics after reattach and some zmx behaviors remain unverified. The proposed Mac/CI lanes are not implemented.

**Fixtures.** The original five Pi and thirteen Claude recordings may be retained only under the owner's conditions: fake paths/user, no real environment values or secrets. The recorded scrub/audit checks are limited, not proof that every payload is secret-free; connector/server names and other payloads still require review. Conditional retention permission is not final pre-commit approval.

**Parent re-verification (2026-10-24).** Independently reran `spikes/s5b-render-pinned/scripts/validate.sh`: exit 0, 17 integration + 1 unit test passing in all four configurations. No spike `target/` or `node_modules/` is tracked. A sweep for the owner's username/email found one leak, the real home path in `spikes/s1-render/out/summary.json` (`fsWrites`). It is now scrubbed to `/home/USER`; no other hits in `spikes/`, `docs/` or top-level docs.

**Round 3 (2026-10-24).** Folded into DESIGN: director-first request routing with an owner inbox and director `inbox`/`answer` tools (§11); rate-limited agents become `Stopped{RateLimited}`, never queued or switched (§11); no director `land` tool, merging is the owner's (§9, §11); Claude always `--permission-mode auto` (§10); a generic `--mcp` flag for the owner's `mcp` extension and no Demi code in other extensions (§10); headless Claude skips trust natively, and attach prompts then writes root trust on yes (§8). Round 4 (Q13, Q35–Q37) answered: director answers or escalates by prompt only; `rpiv-ask-user-question` used as is; no land action; notifications stay desktop/bell/kitty.

**Defaults review (2026-10-24).** Owner reviewed Defaults A–AA one by one: all accepted except D (one global director; any agent spawns its own subagents; parent-first escalation), F (central workspaces colocated as git worktrees via `jj workspace add --colocate`, verified on jj 0.46.0), J (MCP `inherit` by default) and R (ACP schema crate `agent-client-protocol-schema =1.12.0` as the vocabulary). Folded into DESIGN §3, §7, §9, §10, §11.

**Next action (superseded by M1 above).** Design review is complete enough to start M1: create the product Cargo workspace with a pinned toolchain and `Cargo.lock`, re-express §7 in ACP types, and write bounded M1 tickets. Fixtures still need the owner's final pre-commit check. Remind the owner to run the real-Mac check last, before M1 exit.