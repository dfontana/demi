# S2 result: per-agent shim

**Verdict: the pattern works.** A detached, protocol-ignorant shim keeps the harness child alive across a `kill -9` of the daemon. It keeps draining stdout into a seq-numbered log while no client is connected, and a restarted daemon resumes from its persisted seq with no gaps. Framing is LF-only, and 2 MiB records and records containing U+2028/U+2029 come through byte-identical. Two things in `process-model.md` need changing before this is production-safe: the systemd/launchd kill semantics and the socket path length (see "Contradictions").

Files: `shim.mjs` (174 lines), `fake-harness.mjs`, `fixture.mjs`, `daemon.mjs`, `test.mjs`. Run with `node test.mjs` (Node 26.11.1, no dependencies, uses a fresh `/tmp/s2-*`, makes no network calls).

## Test output (actual, Linux 6.19, Node v26.11.1)

```
run1: daemon killed -9 after seq 12 (shim=2924494 child=2924501)
PASS shim and child alive after daemon kill -9
PASS events.log still growing with no client (12 -> 22 records in 1s)
PASS persisted lastSeq=12, run1 last printed=12 (<=1 at-least-once window)
PASS restarted daemon finished cleanly ({"code":0,"sig":null})
PASS run2 resumed at seq 13 == persisted+1 (13)
PASS run2 contiguous 13..55, no gaps/dupes
PASS run2 saw agent_settled
PASS get_state correlated response: {"type":"response","command":"get_state","id":"gs-1",...}
PASS daemon got exit notification: EXIT {"event":"exit","code":0,"signal":null,"lastSeq":55,...}
PASS exit.json code=0 signal=null / child exited / shim exited after ack_exit / shim.sock removed
PASS events.log seqs contiguous 1..55; exit.json lastSeq=55 == log records
PASS 2 MiB record intact in log (line 2097257 bytes); byte-identical at daemon (sha dfb189002cd4)
PASS U+2028/U+2029 record parsed intact (one record, not split); raw E2 80 A8 bytes in log; byte-identical at daemon
PASS shim logged clean client disconnect after kill -9
PASS launcher (pgid 2924535) killed with SIGHUP+SIGKILL to its group
PASS shim b survived; ppid,pgid,sid=[1 2924543 2924543]; shim is its own session leader (setsid)
RSS idle shim=50996 KiB, idle fake-harness=49136 KiB, shim a while streaming (after 2 MiB record)=59448 KiB
PASS agent b orderly shutdown via close_stdin (exit code 0)
INFO absolute socket path 148 bytes: EINVAL
PASS long-dir shim (bound relatively) reachable via short dir symlink /tmp/s2-DFAbbQ/L/shim.sock
PASS no stray processes (0)
RESULT: ALL PASSED
```

I ran one manual check by hand: `kill -9` on the **shim** closes the child's stdin, and the fake harness shuts down in an orderly way. That fails safe. It leaves no `exit.json` and leaves a stale `shim.sock` behind.

## Design choices

- **Log format: `<seq>\t<raw line>\n`.** A child line never contains LF, because we split on LF. So the record is just the child's raw bytes with a decimal prefix: no re-escaping and no copying of 2 MiB payloads into a JSON envelope. It is greppable, `tail -f`-able, and recoverable by a linear scan. On startup the shim rebuilds a byte-offset index (`offsets[seq-1]`), truncates any torn tail, and continues numbering, so a relaunch in the same directory keeps seq monotonic. I rejected two alternatives:
  - Length-prefixed binary: it is unreadable, and LF framing already holds.
  - ndjson-wrapped (`{"seq":..,"line":".."}`): it doubles the escaping cost on large records.
- **The file is the buffer.** stdout is always read and appended with `writeSync`. Each client has a cursor (`next`), and `pump()` copies records from the file to the socket until `write()` returns false, then resumes on `drain`. Catch-up and live follow use the same code path. A slow or absent client never throttles the child, and shim memory does not grow with client lag.
- **Socket protocol.** Requests are LF-delimited JSON with an `op` field: `read{from}`, `write{line}` (rejected if it contains LF), `signal{sig}`, `status`, `close_stdin` and `ack_exit`. The shim sends two kinds of output on the same stream:
  - raw log records, whose first byte is a digit;
  - JSON replies and the `{"event":"exit",...}` notification, whose first byte is `{`. The exit notification is sent only after that client has caught up to the final seq.

  Dispatching on the first byte keeps the shim protocol-ignorant while still multiplexing.
- **Exit.** The shim writes `exit.json` atomically (tmp + rename) on child `close`, which fires after stdout has fully drained. An unterminated final line is flushed as a record first. The shim then lingers until `ack_exit`, unlinks the socket and exits.
- **Detach.** The shim is started with `spawn(..., {detached:true, stdio:'ignore'}).unref()`, which calls `setsid()`. It ignores SIGHUP and SIGPIPE. It survived SIGHUP and SIGKILL sent to its launcher's process group and was reparented (ppid=1).
- **Spike daemon.** `last_seq` is persisted (atomic rename) after each event. Intent is persisted before effects (`prompted`, `getStateSent`, `closeSent`).

## Edge cases found

1. **At-least-once replay.** The daemon persists `last_seq` *after* processing. A crash in between re-delivers up to one record, or a whole batch if writes are batched into SQLite. Consumers must be idempotent per seq. This run happened not to hit the window.
2. **Spawn race.** The shim unlinks a stale `shim.sock` before binding. Two concurrent spawns for the same agent would steal each other's socket. The real shim needs `flock(agentDir/shim.lock)` held for its lifetime, which also gives a liveness probe that doesn't depend on the socket.
3. **Shim killed is not child exited.** The child gets EOF (or SIGPIPE if it is mid-write) and dies, but there is no `exit.json` and the socket is stale (ECONNREFUSED). The spike daemon would *respawn* a shim in that state. The real demid must instead mark the agent `interrupted` from the registry status and not relaunch.
4. **Signals hit only the child pid.** Pi's bash-tool grandchildren would not receive them. Spawn the child in its own process group and offer `signal{sig, group:true}` → `kill(-pgid)`.
5. **Unbounded growth.**
   - `events.log` has no rotation, and `agent_end` can carry the whole transcript. Use a per-launch log (`events.<launch>.log`) and prune on park.
   - The in-memory index is O(records). Native code can use a sparse index.
   - Writes to child stdin are not backpressured. That is acceptable for small commands.
6. **No fsync.** A host crash can lose the log tail. That is consistent with "lost turn, not corrupt state".
7. **Orphaned shims.** If the registry is lost, a shim that never receives `ack_exit` lingers forever. Add a linger timeout (for example 24 h after exit) or a demid startup sweep of `agents/*/exit.json`.
8. **More than one client.** The spike accepts several clients. The design says "one control connection". Prefer *take-over* semantics, where a new connection evicts the old one, so a hung daemon cannot wedge the agent.

## RSS

- Idle Node shim: **~51 MB**, and ~59 MB after relaying a 2 MiB record. That is about the same as the fake harness itself (~49 MB). The cost is the V8 baseline, not the shim's logic.
- With 10 parked-but-alive agents, that is about 0.5 GB of pure overhead.
- A native shim (Rust with `std` plus `poll`/`mio`, no tokio; or C/Zig in the style of conmon) is typically **1–3 MB RSS** and starts in under 1 ms.

**Recommendation: write the real shim natively.** It's ~300 lines of poll loop, written once. Keep this Node version as an executable spec and test oracle; the same `test.mjs` can drive the native shim, because the protocol is byte-defined.

## macOS and recommendations for the real shim

- **setsid.** POSIX `setsid()` exists on macOS, and Node's `detached:true` uses it there too. A native shim should `fork` + `setsid` itself, or use `posix_spawn` with `POSIX_SPAWN_SETSID` (glibc ≥ 2.26; macOS has it as an Apple extension, so verify it on the target).
- **sun_path limit (104 bytes on macOS, 108 on Linux).** Node raised **EINVAL** for a 148-byte path on Linux. Approximate path lengths:
  - `~/.local/state/demi/agents/<26-char id>/shim.sock` is about 85 bytes for `/Users/<name>`. That is too close to the limit, and it breaks with long usernames, custom `XDG_STATE_HOME`, or test dirs under macOS `$TMPDIR` (`/var/folders/xx/<30 chars>/T/`, already ~50 bytes).

  Proven fix:
  - The shim `chdir(agentDir)` and binds the **relative** name `shim.sock`, so the shim never hits the limit.
  - Clients connect through a **short path**. The test used a directory symlink (`/tmp/.../L -> longDir`). For production, let the shim also bind, or demid symlink, `<runtime>/demi/s/<agent-id>.sock`, where `<runtime>` is:
    - Linux: `$XDG_RUNTIME_DIR` (`/run/user/<uid>`);
    - macOS: `/tmp/demi-<uid>/`, created 0700 and owner-checked. Do not use `$TMPDIR`, which is long.
  - Validate the byte length at startup and fail closed with a clear error.

  The same problem affects `demid.sock`: `$XDG_RUNTIME_DIR` does not exist on macOS.
- **Socket permissions.** chmod 0600 the socket, which the spike does, and keep the parent directory 0700. On Linux, check the peer with `SO_PEERCRED`; on macOS, use `getpeereid`.

## Contradictions with `process-model.md`

1. **"Upgrade demid: just restart it; shims keep the agents alive"** is false under the service managers the doc names. systemd `--user` units default to `KillMode=control-group`, which kills every process in the unit's cgroup, shims included, regardless of `setsid`. Fixes:
   - Linux: start each shim in its own transient scope (`systemd-run --user --scope`, or the D-Bus `StartTransientUnit`), or set `KillMode=process`. Scopes are cleaner.
   - macOS launchd: set `AbandonProcessGroup=true` on the demid job. `setsid` already moves the shim out of demid's process group, but launchd also reaps on job exit in some configurations.

   This was not exercised here: the test ran outside a managed unit.
2. **The `shim.sock` location** under `~/.local/state/.../agents/<id>/` needs the short-path indirection above, and `$XDG_RUNTIME_DIR` needs a macOS fallback.
3. **"Lingers until the daemon acknowledges"** needs a timeout or GC path (edge case 7).
4. **"Replay `events.log` from `last_seq_processed`"** is at-least-once. The doc should say consumers dedupe by seq.
5. **The doc is silent on seq continuity across relaunches in the same agent dir.** The spike continues numbering; per-launch logs are recommended instead.

**Next action:** port `shim.mjs` to a small native binary with an flock lock, its own process group for the child, short-path sockets and a linger timeout. Then run the same `test.mjs` against it, plus one systemd-scope test and one macOS run.
