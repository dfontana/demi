# Owner try-outs and live checks

These use your real Pi, models and credentials, so only you run them. They are not authorization for extra live calls or fixture recording by agents. Note anything surprising in the [log](#log); a confusing moment is a finding even if nothing broke. The completed M1 and M2-14 checklists are in jj history (`jj file show -r pplnkzzl- docs/DOGFOOD.md`).

Setup: Pi 1.4.0, `zmx` and `jj` on `PATH` (`DEMI_PI_COMMAND` / `DEMI_ZMX_COMMAND` JSON argv arrays override them). Use an isolated candidate before changing the owner's runtime. Normal restarts interrupt active headless work; stable zmx attachments remain. **When upgrading from the old shim build**, first use that build to leave all attachments and stop/park every writer (including the director); verify none remain, then stop the old daemon. Only then replace the binary. Do not use a rolling `demi daemon restart` to cross this boundary. Demi's files: state in `~/.local/state/demi/` (`demi.db`, `demid.log`, per-agent logs), workspaces in `~/.local/share/demi/workspaces/`, sockets and zmx sessions in `/tmp/demi-<uid>/`.

## Owner try-outs

These remain outstanding M3 acceptance checks ([ROADMAP](ROADMAP.md)); the image/Mermaid terminal checklist and probe limitation are in [STATUS › Owner next](../STATUS.md#owner-next) and Known limits. The real-Mac check below is also outstanding M3 owner acceptance.

1. **Stale workspaces** (M3-02). `demi dispatch --isolated --name lander "write hello.txt"` from a repo; once idle, `jj squash --from demi-lander@ --into @`. `demi diff lander` refuses (stale) and `demi ls` shows `stale`. `demi send lander "write bye.txt"`: the turn runs, `stale` clears and `demi diff lander` shows only the new file.
2. **Extension UI and the queue** (M2-16/17). On a busy worker your extensions' status entries (e.g. `mcp N/M`) show under the input; widgets only from extensions that send plain text over RPC (your `todo` widget is TUI-only). Send a follow-up (Alt+Enter): it shows as `Follow-up: …`; Alt+↑ returns it to your draft while the turn runs on; other agents' queued messages stay as one `Also queued: N` line. If Alt+↑ only recalls your last sent message, the terminal isn't sending Alt+↑ (seen over SSH with Termius emulating xterm-256color).
3. **Sleep/wake.** With a worker busy, sleep and wake the machine; check `demi ls`, reopen the TUI and resume only if the agent is `interrupted`.

## Disposable managed-workspace journey

This is the runnable owner check for explicit placement, sibling coordination, folding and a managed review handoff. It uses `crates/demi-it`'s disposable `World`: each test gets a temporary `HOME`/XDG state, fresh Git-backed jj repos, a temporary daemon socket, and Demi's fake Pi harness. It does not connect to the installed Demi daemon or use a real Pi, model, credential or owner repository.

From the repository root, keep Cargo output under the Demi cache and run the focused CLI/daemon suites:

```sh
export DEMI_CACHE_DIR="${DEMI_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/demi/dogfood}"
mkdir -p "$DEMI_CACHE_DIR"
CARGO_TARGET_DIR="$DEMI_CACHE_DIR/target" \
RUSTUP_TOOLCHAIN=1.96.1 \
CARGO_PROFILE_DEV_DEBUG=0 \
CARGO_PROFILE_TEST_DEBUG=0 \
cargo test -p demi-it --locked --test cli --test workspace_api --test workspace_journey -- --nocapture
```

The journey checks that explicit `--shared` stays in the requested checkout while `--isolated --base` provisions and records a linked workspace; cross-repository sharing and invalid sources/bases refuse without a fallback launch. It then has siblings exchange a contract on their parent board without changing their transcripts, folds a committed child's work into the original lead's workspace, and has that lead reap the isolated child while retaining its own workspace. A managed review publish is refused while the unfurled/unreaped descendants remain; after folding and cleanup, the lead publishes and the owner can inspect the exact pinned base/tip and point-in-time verification in `demi review get`. The test suite runs the CLI and RPC workflow against fake Pi throughout; it is not permission to run a live harness call.

## Disposable director-thread journey

Use the same temporary-state fake-Pi `World` as the workspace journey. Build from the candidate rather than restarting the owner's daemon:

```sh
RUSTUP_TOOLCHAIN=1.96.1 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  cargo test --offline --locked -p demi-it --test daemon director_threads_cases::
RUSTUP_TOOLCHAIN=1.96.1 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  cargo test --offline --locked -p demi-it --test tui tui_launches_named_peer
```

The owner opens Demi on the primary and uses `space n` to name a peer. To switch from the prompt in Insert mode, press Esc twice, `g` in the tree, then `i` to return to the new conversation; selecting the tree row also switches it. Each conversation retains its own draft and history; switching does not park the previous director. A director can start a named peer with a seed task, but that does not put the peer in its tree: attempts to see or control the peer by id fail, and the peer's results and questions reach its own tree and the owner only. A daemon restart restores identities and history but does not replay prompts; `demi director new` still retires only the primary. On a candidate installation, an already-running bridge needs a harness relaunch to gain new tools; don't treat this scripted journey as a live Pi or Mac check.

For the separate repository-board change, have the primary dispatch into a disposable repository and a peer dispatch into its linked checkout. Before dispatch, the peer cannot see the primary's board. After dispatch, use `board_read(action: "repos")` to discover the shared board, post a contract and reply, and read it as the owner using `demi repo-board`. Mentioning the other director must not wake it or grant access to its transcript, results, inbox, or parent board. A third director dispatching into a clone gets a separate board. Restart the daemon and inspect the same notes without resuming a director.

## Feature-review candidate

Owner-only acceptance, not yet run. Use a disposable Git-backed jj repository, temporary Demi state and a candidate build—not your installed daemon or registry. Follow the [two-round exercise](FEATURE-REVIEW-MVP.md#cli-handoff-and-owner-acceptance-script). Reopen Demi, press `space v` without selecting an agent, and within 30 seconds identify what changed, pending decisions, open blockers, current evidence gaps and approval. Verify round 1 evidence and approval remain in `demi review get <feature> --round 1`, not in round 2. Escape should preserve the original pane and draft.

For the real-terminal check, run the printed Hunk command yourself. Verify the first pair, then verify the second pair after explicitly reloading the same window. Close Hunk and verify Demi's metadata is still readable and the saved window ID is only advisory. Do not assume Hunk restores notes or anchors after reload or closure. Try this on Linux and later on a real Mac.

## Real-Mac check

Outstanding M3 owner acceptance, whenever the Mac is available. Nothing in Demi has run on macOS. Needs the Xcode Command Line Tools (`xcode-select --install`) for the C build of `helix-core`'s `tree-house` and SQLite. Stop at the first failure:

1. `cargo test --workspace --locked` (the TUI PTY tests are in Rust; some other integration fixtures still use Python 3); report failures with output.
2. Dispatch two or three short isolated workers, open the TUI, answer a question, attach to one (`space a`) and return. Quit the terminal application itself (Cmd+Q) while an agent is busy: agents should survive under launchd (unverified; [ROADMAP › Owner checks](ROADMAP.md#owner-checks)). Watch the socket under `/tmp`, flock, zmx attach and exit watch, terminal restore after attach and `$EDITOR`, kitty keyboard handling.
3. Sleep and wake with an agent busy, then `demi ls`.

Not testable in a short run: whether macOS's periodic `/tmp` cleaning removes a long-idle daemon's or agent's socket; if `demi` later can't reach one, log it.

## Log

| Date | Machine | Step | What happened |
|---|---|---|---|
| 2026-10-30 | Linux (Fedora 43, kitty), Pi 1.4.0, zmx 0.8.1, jj 0.46.0 | M1 1–5 | Pass: three isolated workers, one asked; agents survived closing the window; reopened TUI had every transcript; inbox answer continued the agent. |
| 2026-10-30 | Linux | M1 6 | Pass: attach wait and Ctrl+C cancel; attach, prompt in Pi, return appended after history; Ctrl-\ detach and reattach; closed the window while attached and reattached to the same zmx session. Pi consumed Ctrl+C without exiting; SIGINT to the exact Pi PID exercised the helper's receipt. Kitty graphics not tried. |
| 2026-10-30 | Linux | M1 7–8 | Pass: landed one agent with `jj bookmark set` after `demi stop`; forget/remove, name reuse, daemon stop/start. Finding: `demi-<ulid>@` names didn't say which agent (fixed by M3-03). |
| 2026-10-30 | Linux | crash, extras, palette | Pass: SIGKILL of Pi mid-question → `interrupted` with stderr tail, `demi resume` re-asked and finished; daemon restart mid-turn; multi-line paste; `Ctrl+G` with `hx`; light palette by eye. Sleep/wake not run. |
| 2026-11-01 | Linux, M2 build | M2-14 1–7, 9 | Pass: one director across two TUIs; three workers, third queued until idle park freed a slot; results pushed unprompted; a question routed to the director, owner answered first, the director's late answer refused; tools + MCP loadout; slash commands, `/model` picker, Shift+Tab, busy `/compact` refused; auto-park and relaunch on the same session; `director new` with children moved. UX findings fixed then. Step 8 not run. |
| 2026-11-03 | — | M2-14 decide | `/vibe` let go; profiles removed; M2-16/17 built (owner). |
| 2026-11-04/05 | Linux, over SSH from iOS (Termius) and kitty | daily use on Demi | Director plus up to 23 workers on Demi's own TUI work. Findings fixed in the dogfood batch (ROADMAP). Held Backspace and Alt+↑ failed over SSH with Termius emulating xterm-256color; switching Termius to `linux` emulation fixed Backspace (owner, 2026-11-05). |
| 2026-11-18 | — | owner report | `@` completion (M3-01) and notifications tested; the post-cleanup build in use; M2 called done. |
