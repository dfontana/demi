# Attach: host handoff and recovery

Pi cannot share a session writer between RPC and its interactive UI. Demi pauses its transcript while attached and catches up after Pi exits. From the owner TUI, `Space a a` starts attach/rejoin directly and shows the existing `Attaching to …` handoff progress. Detaching with `Ctrl+\` only closes the zmx client; reattach with `Space a a` or `demi repair attach <agent>`. Use `demi repair attach --id <agent-id>` to select an exact full ID without name or prefix resolution. Quit Pi to give control back. Demi's [General `/new`](../../README.md#a-fresh-general-conversation) requires the writer lease back first. Switching to another session in Pi (for example with `/new` or `/resume`) isn't supported: those files remain in Pi, and Demi resumes its original session. Make persistent model/thinking changes through Demi, not only in the attached UI.

## Owner recovery

A previously launched, parked worker can attach directly to its saved session when writer proof, workspace and capacity checks pass. This starts interactive Pi, not a headless Resume turn. A dispatch parked before its first launch must still be admitted normally: its workspace may not be ready and its original task hasn't run. If capacity is full, wait for a slot and retry attach.

Default attach waits for a settled turn; answer an outstanding question in the inbox to let that turn finish. From the CLI, Ctrl+C cancels a still-cancellable wait; in the TUI it interrupts the selected agent. To cancel a pending wait explicitly, use `demi repair attach --release <agent>` before RPC stdin closes. Quitting or disconnecting a waiting TUI doesn't cancel its request. `demi repair attach --force <agent>` aborts the turn and discards queued input.

If a lease remains after an apparent exit, inspect the refusal and the daemon log. `demi repair attach --release <agent>` can also end a stranded lease: it refuses a listed zmx session and requires positive writer proof even if the zmx probe fails. It does not start Pi. If proof is missing, a free lock or absent PID is not enough; don't remove lock or proof files. See [upgrade and rollback](../../docs/OPERATIONS.md#upgrade-an-existing-runtime) before replacing binaries.

## Host integration

- Start with `attach.begin`. Treat it as a possibly long, persisted handoff, not a synchronous foreground launch. Keep request answering and interruption usable while it waits. A disconnected host doesn't roll the handoff back.
- The returned argv attaches to a daemon-created session. Run it directly in the returned cwd with inherited terminal FDs, merge the provided env, and **unset** the keys in `unsetEnv` (notably `ZMX_SESSION`). Command overrides can add argv entries; don't shell-join them. Restore the terminal on success or failure.
- Report the end of the foreground client with `attach.end` and the same lease ID. This is a status check, not a writer release: zmx can still own Pi after the client exits. Read the refreshed transcript after completed hydration; it isn't live output from zmx.

Demi waits for prompt receipts and confirmed idle before ending RPC, then requires generation-specific proof before another writer starts. On return, zmx disappearance alone proves neither cleanup nor that Pi ever started. Hydration is display-only and never replays a prompt.
