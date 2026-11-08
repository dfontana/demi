# Owner try-outs and live checks

These use your real Pi, models and credentials, so only you run them. They are not authorization for extra live calls or fixture recording by agents. Note anything surprising in the [log](#log); a confusing moment is a finding even if nothing broke. The completed M1 and M2-14 checklists are in jj history (`jj file show -r pplnkzzl- docs/DOGFOOD.md`).

Setup: Pi 1.4.0, `zmx` and `jj` on `PATH` (`DEMI_PI_COMMAND` / `DEMI_ZMX_COMMAND` JSON argv arrays override them). Install with `RUSTUP_TOOLCHAIN=1.96.1 cargo install --locked --path crates/demi`, then `demi daemon restart`. Demi's files: state in `~/.local/state/demi/` (`demi.db`, `demid.log`, per-agent logs), workspaces in `~/.local/share/demi/workspaces/`, sockets and zmx sessions in `/tmp/demi-<uid>/`.

## Owner try-outs

These remain outstanding M3 acceptance checks ([ROADMAP](ROADMAP.md)); the image/Mermaid terminal checklist and probe limitation are in [STATUS › Owner next](../STATUS.md#owner-next) and Known limits. The real-Mac check below is also outstanding M3 owner acceptance.

1. **`@` file completion** (M3-01). In a worker's input type `@` and part of a file name: the popup lists matching paths from its cwd (ignored files such as `target/` absent); Tab or Enter inserts `@path ` and only the next Enter sends. Pick a directory: the popup searches inside it. Try `@~/` and `@../` (one level, the form you typed kept). ↑ recalls an earlier message containing `@` and Enter resends it. `me@example.com` opens nothing. Check Pi reads a file you named, including a quoted `@"path with spaces"`.
2. **Stale workspaces** (M3-02). `demi dispatch --isolated --name lander "write hello.txt"` from a repo; once idle, `jj squash --from demi-lander@ --into @`. `demi diff lander` refuses (stale) and `demi ls` shows `stale`. `demi send lander "write bye.txt"`: the turn runs, `stale` clears and `demi diff lander` shows only the new file.
3. **Extension UI and the queue** (M2-16/17). On a busy worker your extensions' status entries (e.g. `mcp N/M`) show under the input; widgets only from extensions that send plain text over RPC (your `todo` widget is TUI-only). Send a follow-up (Alt+Enter): it shows as `Follow-up: …`; Alt+↑ returns it to your draft while the turn runs on; other agents' queued messages stay as one `Also queued: N` line. If Alt+↑ only recalls your last sent message, the terminal isn't sending Alt+↑ (seen over SSH with Termius emulating xterm-256color).
4. **Desktop notification** (M2-14 step 8). With another window focused, have a worker ask a question: a desktop notification appears and kitty's title shows `demi (N)`; nothing for the agent you have focused.
5. **Sleep/wake.** With a worker busy, sleep and wake the machine; check `demi ls`, reopen the TUI and resume only if the agent is `interrupted`.

## Real-Mac check

Outstanding M3 owner acceptance, whenever the Mac is available. Nothing in Demi has run on macOS. Needs the Xcode Command Line Tools (`xcode-select --install`) for the C build of `helix-core`'s `tree-house` and SQLite. Stop at the first failure:

1. `cargo test --workspace --locked` (needs Python 3 for the PTY tests); report failures with output.
2. Dispatch two or three short isolated workers, open the TUI, answer a question, attach to one (`space a`) and return. Quit the terminal application itself (Cmd+Q) while an agent is busy: agents should survive under launchd (unverified, DESIGN §14 gap 23). Watch the socket under `/tmp`, flock, zmx attach and exit watch, terminal restore after attach and `$EDITOR`, kitty keyboard handling.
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
