# Operating Demi

## Configuration and state

Demi uses XDG paths on Linux and macOS. Configure it in
`$XDG_CONFIG_HOME/demi/config.toml` (default `~/.config/demi/config.toml`).
For example:

```toml
[director]
name = "Demi"
exclude_tools = ["subagent"]
```

The optional name affects the primary director, not its Pi `/name` label or peer names. To reset a previously configured name, set it explicitly to `"director"`; removing the key keeps the saved name. Excluding the Pi `subagent` tool from directors keeps their delegation in Demi, not in a second orchestrator. Other than `[limits]`, which reloads live, config is read at daemon startup; expect launch settings to affect new processes, not an existing Pi session.

- For diagnostics, look in `$XDG_STATE_HOME/demi` (default `~/.local/state/demi`), notably `demid.log`. The state directory also holds the agent registry and a separate `reviews.db` for durable owner review records. Back up a consistent SQLite database (a SQLite backup, or a quiesced copy including applicable WAL state), not just the main file of an active writer.
- Pi session files and linked workspaces are under `$XDG_DATA_HOME/demi` (default `~/.local/share/demi`). Logs and build caches are not substitutes for session files, review records, or source backups.
- The socket and Demi's zmx runtime default to `/tmp/demi-$UID`. If overriding with `DEMI_RUNTIME_DIR`, keep the path short. For alternate executables or wrappers, set `DEMI_PI_COMMAND` and `DEMI_ZMX_COMMAND` as nonempty JSON argv arrays in the daemon environment, not shell snippets.

## Upgrade an existing runtime

An ordinary `demi daemon restart` interrupts headless work. A stable interactive attachment can remain in zmx. Reopen clients and explicitly resume the headless agents you want to continue; don't reissue the interrupted prompt blindly.

For a **breaking protocol or writer-lifecycle upgrade**, first use the **old** runtime to leave attachments and stop all live writers, including directors. Quit Pi rather than detaching. Stop the old daemon with `demi daemon stop` and verify no old writers remain before replacing the binary. In particular, stopping a shim-based daemon alone does not retire its shims. Back up durable state before the cutover. Do not do a rolling restart across this boundary: surviving Pi processes won't reload the embedded bridge, and an older build may not honor a newer writer fence. Quiesce and prove cleanup before rollback as well; do not delete a lock or proof file to force a start.

## Remove an agent or a workspace

Stop the agent and deal with children and other workspace users first. A standalone owner forget can leave dormant agents without a usable workspace; combined removal refuses other registered users even while dormant. Inspect or preserve the work before selecting destruction:

- `demi remove <agent>` removes Demi's agent record and launch logs; it keeps the workspace. It never deletes the harness session.
- `demi forget <creator>` unregisters an eligible workspace but keeps its directory. If you want Demi to delete an owned source directory, request `--delete-dir` **on the initial forget**; retaining it relinquishes ownership and there is no later Demi delete of that directory. Review any preserved stale edits in the result before continuing.
- `demi remove <creator> --forget-workspace` combines eligible destructive forget and removal. Removing only a joiner must not dispose of the creator's workspace. See [cache cleanup](STORAGE.md#clean-up-safely) if you only need disk space.

A cache warning can mean source deletion already succeeded. Inspect the message and fix the cause before retrying. Combined removal keeps the creator on a cache-deletion failure so you can retry that removal.

## Review and Hunk

Use `demi review get <feature>` or the read-only `space v` view. Record checks, gaps and approval against the exact round and tip you reviewed. Owner-created reviews from external Git-backed jj checkouts compare explicit commit pairs; they are not managed handoffs. For a managed handoff, if publication reports that snapshotting advanced the workspace tip, verify the returned tip and publish again explicitly.

Run `demi review hunk <feature> [--round N]` to print an exact two-endpoint command from the recorded workspace. Run it yourself. For reload, inspect the intended window with `hunk session list --json` or `hunk session get <id> --json`, bind its exact ID with `demi review bind <feature> --session-id <session-id>`, then use the printed reload command. This expects Hunk's two-endpoint `session reload ... --source ... -- diff <base> <tip>` form; check your Hunk build's help if it differs.

A saved window ID is advisory, not proof of the loaded repo or range. Verify both in Hunk. If reload is unavailable, open the exact pair in a compatible window and rebind, or review without Hunk. Don't substitute a working-copy diff for a missing revision. Demi does not keep commits reachable; if an endpoint becomes unavailable, recover it outside Demi or publish a new round. Keep durable conclusions in Demi; it does not import or restore Hunk notes or anchors. Approval itself does not move refs or authorize an agent to land.

## Phone notifications

Optional: put the following in the config and restart the daemon. `curl` must be on the daemon's `PATH`. Subscribe to the same server and topic in the ntfy app.

```toml
[notify.ntfy]
server_url = "https://ntfy.sh"
topic = "replace-with-a-long-random-topic"
```

Both fields are required, or omit the whole section. Use an HTTP(S) server URL with no credentials, query or fragment, and a topic of 1–64 ASCII letters, digits, underscores or hyphens. Prefer HTTPS and a long unguessable topic: topics on ntfy.sh are public. For immediate delivery from a self-hosted server to iOS, see ntfy's [server-side forwarding settings](https://docs.ntfy.sh/config/#ios-instant-notifications).

Alerts are best-effort with no delivery guarantee. They send the director name and a generic status, not the question, error details or transcripts. Expect attention for a director's headless questions or failures and for successful completion when its subtree is quiet. Worker settlements by themselves do not send phone alerts. An attached director has no live question/error feed in Demi, and an attachment prevents a quiet-tree alert.
