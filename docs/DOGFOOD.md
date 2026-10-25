# M1 owner runs (ticket 13)

Two runs, in this order: the Linux dogfood run, then the real-Mac check (Q28), last, before M1 exit. Both use your real Pi and your credentials, so only you run them. Note anything surprising in the log at the bottom (or tell Claude) as you go; a confusing moment is a finding even if nothing broke.

## Setup (both machines)

- `pi` 1.2.0, `zmx` and `jj` on `PATH`. Demi runs `pi` and `zmx` by name; `DEMI_PI_COMMAND` / `DEMI_ZMX_COMMAND` (JSON argv arrays) override them.
- Build: `RUSTUP_TOOLCHAIN=1.96.1 cargo install --locked --path crates/demi` (or run `target/debug/demi` from a build).
- Demi's own files: state (registry `demi.db`, `demid.log`, per-agent shim logs) in `~/.local/state/demi/`; agent workspaces in `~/.local/share/demi/workspaces/`; sockets and zmx sessions in `/tmp/demi-<uid>/`. Demi does not change `~/.pi`; it loads its session-trace hook with `--extension` from its state dir.
- Pick a scratch jj repo you don't mind agents editing (colocated with git is the main path; a plain jj repo also works). It needs a `trunk()` (e.g. a `main` bookmark), or pass `--base`.

## Linux dogfood run (the M1 exit scenario)

1. **Three workers.** From the repo:
   ```sh
   demi dispatch --isolated --name a "<small task 1>"
   demi dispatch --isolated --name b "<small task 2>"
   demi dispatch --isolated --name c "Ask me which of two approaches to take with your ask_user_question tool, then do it"
   ```
   The first command starts the daemon. `demi ls` shows each agent's state and workspace.
2. **Watch in the TUI.** Run `demi`. Tree on the left, transcript on the right, input at the bottom. Keys: `j`/`k` agents, `Tab` panes, `,`/`.` move between tools, `Enter` expands a tool, `t` toggles thinking, `i` focuses input (Enter sends, Alt+Enter queues a follow-up), `Ctrl+C` interrupts the selected agent, `r` opens the inbox, `Space` then `?` shows help, `q` quits from the tree. Send a steer to one busy agent.
3. **Close the terminal** while at least one agent is working — close the window, not `q`. Agents keep running under their shims and the daemon.
4. **Reopen** a terminal and run `demi`. Every agent should be there with its transcript intact, and busy ones still streaming.
5. **Answer the question.** Agent `c`'s question shows in the inbox (`r` in the TUI, or `demi inbox` then `demi answer <id> <value>`). Inside the inbox, `j`/`k` choose, `Enter` answers, `Ctrl+X` cancels. The agent should continue.
6. **Attach** to one worker: select it and press `Space a`, or `demi attach a`. Demi waits for the current turn to finish (`--force` interrupts instead), then hands you Pi's own TUI. Do something there (a prompt; try `/new` or `/resume` too if you like). Leave with Ctrl-\ to detach (the agent stays attached and Demi won't write to it), or exit Pi to give it back. After exit, Demi's transcript should include what you did in Pi.
7. **Merge one by hand.** The agent's workspace path is in `demi ls --json` (`cwd`). Review with jj from your repo (`jj log`, `jj diff -r <change>`) and land it however you normally do. Demi has no merge or land command; merging is yours (Round 3).
8. **Clean up.** `demi stop <agent>` parks one (ends its process); `demi stop --kill <agent>` ends it. `demi daemon stop` stops the daemon; agents keep running until stopped. Workspace removal isn't in the CLI yet: `jj workspace forget demi-<id>` and delete the directory under `~/.local/share/demi/workspaces/` yourself.

Also worth trying if you have time: `demi daemon restart` mid-turn; a slow `$EDITOR` from the input (in Normal mode); pasting multi-line text; laptop sleep and wake with an agent busy.

## Real-Mac check (Q28, last)

Same setup on the Mac. Nothing in Demi has run on macOS yet; CI's macOS lane has never run, and cross-checks for crates using SQLite or the Helix grammar bindings can't be done from Linux. Run, in order, stopping at the first failure:

1. `cargo test --workspace --locked` (needs Python 3 for the PTY tests). Report failures with output.
2. The Linux run's steps 1, 2, 4 and 6, short tasks only. Watch especially: daemon start and the socket under `/tmp`; flock behaviour; zmx attach and the exit watch; terminal restore after attach and `$EDITOR`; kitty keyboard handling.
3. Sleep and wake with an agent busy, then `demi ls`.

## Log

| Date | Machine | Step | What happened |
|---|---|---|---|
| | | | |
