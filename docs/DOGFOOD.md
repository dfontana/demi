# M1 owner runs (ticket 13)

Two runs, in this order: the Linux dogfood run, then the real-Mac check (Q28), last, before M1 exit. Both use your real Pi and your credentials, so only you run them. Note anything surprising in the log at the bottom (or tell Claude) as you go; a confusing moment is a finding even if nothing broke.

## Setup (both machines)

- `pi` 1.2.0, `zmx` and `jj` on `PATH`. Demi runs `pi` and `zmx` by name; `DEMI_PI_COMMAND` / `DEMI_ZMX_COMMAND` (JSON argv arrays) override them.
- Build: `RUSTUP_TOOLCHAIN=1.96.1 cargo install --locked --path crates/demi` (or run `target/debug/demi` from a build).
- Demi's own files: state (registry `demi.db`, `demid.log`, per-agent shim logs) in `~/.local/state/demi/`; agent workspaces in `~/.local/share/demi/workspaces/`; sockets and zmx sessions in `/tmp/demi-<uid>/`. Demi does not change `~/.pi`; it loads its session-trace hook with `--extension` from its state dir.
- Pick a scratch jj repo you don't mind agents editing (colocated with git is the main path; a plain jj repo also works). Pass `--base main` (or another non-root revision) on `--isolated` dispatches when `trunk()` does not resolve to a real base. Demi now refuses any base that resolves to jj's root commit instead of creating an empty workspace. After the first dispatch, check that the workspace (`cwd` in `demi ls --json`) contains your repo's files.

## Linux dogfood run (the M1 exit scenario)

1. **Three workers.** From the repo:
   ```sh
   demi dispatch --isolated --base main --name a "<small task 1>"
   demi dispatch --isolated --base main --name b "<small task 2>"
   demi dispatch --isolated --base main --name c "Ask me which of two approaches to take with your ask_user_question tool, then do it"
   ```
   The first command starts the daemon. `demi ls` shows each agent's state and workspace; a dispatch that fails later (bad base, not a repo) still prints success, so check `demi ls` for `failed` and `demi ls --json` for the reason. Without `--isolated`, an agent works in your own checkout. Names can be reused after `demi remove <agent>` (stop the agent first; failed, never-launched agents can be removed directly).
2. **Watch in the TUI.** Run `demi`. Tree on the left, transcript on the right, input at the bottom. Tree rows show activity/status, context %, cost and open-question count when available; numeric name runs sort naturally (`w2` before `w10`). A newly opened question rings the terminal bell once. Keys: `j`/`k` move between agents only with the tree focused, `Tab` cycles tree → transcript → input, `,`/`.` move between tool and thinking rows (transcript focused), `Enter` or a click expands/collapses the focused row, `i` focuses input (Enter sends, Alt+Enter queues a follow-up), `Ctrl+C` interrupts the selected agent, `r` opens the inbox, `?` opens the help overlay outside the input, and `q` quits only from the tree. Send a steer to one busy agent.
3. **Close the terminal** while at least one agent is working — close the window, not `q`. Agents keep running under their shims and the daemon.
4. **Reopen** a terminal and run `demi`. Every agent should be there with its transcript intact, and busy ones still streaming.
5. **Answer the question.** Agent `c`'s question shows in the inbox (`r` in the TUI, or `demi inbox` then `demi answer <id> <value>`; the CLI needs the full request id and the exact option label, so the TUI is easier). Inside the inbox, `j`/`k` choose, `Enter` answers, `Ctrl+X` cancels. The agent should continue.
6. **Attach** to one worker: select it and press `Space a`, or `demi attach a`. Demi waits for the current turn to finish (`--force` interrupts instead), then hands you Pi's own TUI. Do something there (a prompt; try `/new` or `/resume` too if you like). Leave with Ctrl-\ to detach (the agent stays attached and Demi won't write to it), or exit Pi to give it back. While attached, Demi's transcript of that agent is frozen. After exit, it should include what you did in Pi. After you quit Pi, the CLI says Demi is resuming the agent ("lease retained" means you only detached). If a lease ever gets stuck, `demi attach --release <agent>` ends it and parks the agent; it refuses while Pi or its zmx session is still running.
7. **Merge one by hand.** After the agent settles (or exits), Demi snapshots its workspace and saves a diffstat; `demi ls` shows it in the DIFF column (`+12 -3`, blank when nothing changed). Review with `demi diff <agent>` (prints `(no changes)` when empty), or from your repo with `jj log -r '<base>..demi-<lowercase id>@'` and `jj diff -r demi-<lowercase id>@`. **Confirm the change is non-empty**, and land it however you normally do. A parent that dispatched nested children has more than one commit to land: each nested dispatch froze the parent's earlier work into its `@-` and continued in a new `@`, so land the whole `<base>..demi-<id>@` range, not just `@`. Demi has no merge or land command; merging is yours (Round 3).
8. **Clean up.** `demi stop <agent>` parks one (ends its process); `demi stop --kill <agent>` ends it, and on a parked agent marks it stopped for good. `demi daemon stop` stops the daemon; agents keep running until stopped. `demi forget <agent>` refuses while any agent using the workspace is queued, starting, running, attached or interrupted, and names them. Parked, stopped, exited and failed agents don't block it, but they can't be resumed or relaunched afterwards. Forget first snapshots the workspace, so even unsaved edits stay in your repo as a visible commit (`jj log` shows it), and it keeps the directory by default. **Delete the directory only once its change is merged or you've confirmed you don't want it:** `demi forget <agent> --delete-dir`, either straight away or later after a plain forget. Abandon the leftover commit with `jj abandon` if you don't want it. `demi remove <agent>` deletes its row and Demi launch logs, freeing its name, but keeps its workspace and harness session, so run `demi forget` first; if you didn't, it prints the kept path and the `jj workspace forget demi-<id>` command to run from your repo. `demi remove <agent> --forget-workspace` does both in one step (the same forget as `demi forget --delete-dir`). This refuses a live shim, active attach lease, or workspace still used by another active agent. Harness session files are always retained.

Also worth trying if you have time: `demi daemon restart` mid-turn; a slow `$EDITOR` from the input (in Normal mode); pasting multi-line text; laptop sleep and wake with an agent busy.

## Known M1 limits you will notice

- The TUI now consumes pushed events, not periodic snapshots. It hydrates the latest 200 entries on start, focus change and reconnect; scroll above the loaded top (Up/`k`, PageUp, or wheel) for older pages. Reconnect resets to the newest page. A finished-launch page query still costs according to the size of the launch reduced, and can delay other RPCs on the TUI's worker.
- Finished launch logs expire after 30 days by default (startup/hourly sweeps). Configure `[logs] retention_days = 30` in `$XDG_CONFIG_HOME/demi/config.toml` (default `~/.config/demi/config.toml`) and restart the daemon. `demi show` prints the whole transcript and names expired launches (the harness session file still has them); the TUI names missing launch logs in its status line when encountered while paging. There is no automatic session-file fallback.
- `Ctrl+C` (and `demi interrupt`, which prints them) returns queued steers and follow-ups to that agent's input draft, appended to any existing draft; switching agents does not mix them. `demi attach --force` and a park mid-turn still drop them.
- A crashed Pi shows as `interrupted`: `demi ls` includes its exit code or signal and up to 20 non-empty lines from the last 16 KiB of stderr; the TUI row shows the first reason line, space permitting. The full log is `~/.local/state/demi/agents/<id>/stderr.<n>.log`. `demi resume <agent>` re-checks and continues a cut-off turn; a `send` to an interrupted agent includes the same resume context ahead of your message.
- The TUI rings BEL for newly opened questions, but does not send desktop notifications or set a kitty title badge. Questions already open when the TUI starts do not ring. The deterministic palette regression checks that the tested screen leaves backgrounds at the terminal default and avoids RGB foregrounds; no visual light-terminal or real-Mac run has been done.
- No live transcript while attached; it catches up after you exit Pi. The return appends what you did in Pi and shows a compaction marker without dropping older messages. Navigating with `/tree` alone is not saved and changes nothing; if you navigate and then type, Demi shows a "branch changed in Pi" notice and appends the new branch. Switching sessions replaces the view with the new session. This is display history only and never feeds Pi's model context.
- Restarting the daemon while `demi attach` waits for a turn keeps waiting; the waiting `demi attach` itself loses its connection, so run it again once the turn settles to reach the same lease.
- The TUI can't stop, park or resume an agent or show a workspace diff; use `demi diff <agent>` and `demi forget <agent>` from the CLI.

## Real-Mac check (Q28, last)

Same setup on the Mac. Nothing in Demi has run on macOS yet; CI's macOS lane has never run, and cross-checks for crates using SQLite or the Helix grammar bindings can't be done from Linux. Run, in order, stopping at the first failure:

1. `cargo test --workspace --locked` (needs Python 3 for the PTY tests). Report failures with output.
2. The Linux run's steps 1, 2, 4 and 6, short tasks only. Watch especially: daemon start and the socket under `/tmp`; flock behaviour; zmx attach and the exit watch; terminal restore after attach and `$EDITOR`; kitty keyboard handling.
3. Sleep and wake with an agent busy, then `demi ls`.

## Log

| Date | Machine | Step | What happened |
|---|---|---|---|
| | | | |
