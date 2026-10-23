# S2b/S2c result: native shim, terminal-scope survival, portability

**Verdict: the native shim meets every §4 requirement, with no `cfg(target_os)` and 1.5 MB idle RSS.** It passes S2's full scenario plus the requirements S2 only listed (43/43 checks, 6 runs, all green). It also type-checks for `aarch64-apple-darwin` and `x86_64-apple-darwin`.

**S2c fails, in a known and narrow way.** A `setsid` shim does **not** survive when the systemd unit it was launched from is *stopped*: a scope stop, or any service-unit exit. It does survive when only the launching process dies and the scope stays. There is no portable fix, so this is an owner decision (below).

**Run:** `cargo build --release`, then `cd test && node test.mjs` (Node is a dev-only oracle; fresh `/tmp/s2b-*`, deleted on success). `test/` holds S2's daemon, fake harness (plus `spawn_grandchild`) and fixture, adapted to the Rust binary; `portcheck/` holds the macOS dependency check.

## Implementation (`src/main.rs`)

**Size.** 565 lines after rustfmt, 527 of them code. The release binary is **576,784 bytes** (opt-level s, LTO, strip, panic=abort). It has 28 crates in its lock.

**Dependencies.** `nix` 0.31 (process, signal, fs and user only), `tokio` (current_thread; rt, net, io-util, process, sync, time) and `serde_json`.

**Why tokio and not std+mio:** the multicall binary already ships tokio (§1.5), so the marginal cost is zero. `UnixStream::peer_cred()` hides the one real OS split (`SO_PEERCRED` vs `getpeereid`, which `nix` gates as `cfg(linux_android)` and `cfg(bsd)`, so std+nix would need a hand-written cfg branch). Async writes give per-client backpressure while draining never blocks. Measured cost: 1.5 MB RSS.

**Startup.** The shim `fork`s once. The foreground parent blocks on an O_CLOEXEC readiness pipe and prints `ready <shim-pid> <child-pid> <short-sock>` (exit 0) or `error: …` (exit 1). Launchers therefore get a synchronous, fail-closed start without polling.

**Detached child process.** The forked child calls `setsid()`, points stdio at `/dev/null`, ignores SIGHUP and sets umask 077. It then (1) creates and validates the runtime dir; (2) `chdir(agentDir)`; (3) takes `flock(shim.lock)` non-blocking; (4) rebuilds the sparse index (every 256th record) and truncates a torn tail; (5) unlinks stale sockets *under the lock*; (6) binds relative `shim.sock` and `<runtime>/s/<id>.sock` (0600, ≤103 bytes or fail closed; peer uid must equal ours); (7) spawns the harness with `process_group(0)`, stdin/stdout piped, stderr to `stderr.<n>.log`. `pre_exec` restores the original umask and the default SIGHUP disposition for the harness. All shim fds are CLOEXEC, so an orphaned harness never holds the lock or the readiness pipe.

**Draining.** stdout is read continuously with LF-only `read_until`. Each record is appended as `<seq>\t<bytes>\n`, and an unterminated final line is flushed as a record. Clients copy record-aligned byte ranges straight from the file, so catch-up and live follow share one code path.

**Protocol.** Exactly per §4. A new connection aborts the previous client task (eviction); `exit` is sent only once the client's cursor reaches the final size; `ack_exit` and the linger timeout (`--linger-secs`, default 86400) both unlink the sockets and exit.

## Test output (actual: Linux 6.19 x86_64, rustc 1.99, Node 26.11.1)

```
run1: daemon killed -9 after seq 12 (shim=3280245 child=3280246)
PASS shim and child alive after daemon kill -9
PASS events.1.log still growing with no client (12 -> 22 records in 1s)
PASS persisted lastSeq=12, run1 last printed=12 (<=1 at-least-once window)
PASS restarted daemon finished cleanly / run2 resumed at seq 13 == persisted+1 / contiguous 13..55, no gaps/dupes
PASS get_state correlated response: {"type":"response","command":"get_state","id":"gs-1",...
PASS daemon got exit notification: EXIT {"at":1792802692,"code":0,"event":"exit","lastSeq":55,"signal":null}
PASS exit.1.json code=0 signal=null (close_stdin -> orderly exit) / child exited / shim exited after ack_exit
PASS shim.sock and short socket removed / events.1.log seqs contiguous 1..55 / exit.1.json lastSeq=55 == log records
PASS 2 MiB record intact in log (2097257 bytes) and byte-identical at daemon (sha dfb189002cd4)
PASS U+2028/U+2029 record: one record, raw E2 80 A8 in log, byte-identical at daemon
PASS shim b survived; ppid,pgid,sid=[1,3280527,3280527] (setsid); child pgid,sid=[3280528,3280527] (own group)
PASS second shim for b refused by flock: error: shim.lock held (EAGAIN: Try again): agent already has a live shim
PASS runtime dir 700, short socket 600, agentDir shim.sock 600
PASS new client evicted old one; status: {"childPid":3280528,"exit":null,"ok":true,"op":"status",...}
PASS grandchild 3280683 in child's group 3280675
PASS group SIGTERM killed child+grandchild; {"code":null,"event":"exit","lastSeq":1,"signal":"SIGTERM"}
PASS shim killed -9 -> child saw stdin EOF and exited / no exit.1.json; stale short socket left (=> interrupted)
PASS relaunch on same agent dir: flock free, stale socket replaced / torn tail truncated; seq continued 1..2
PASS unacked exit: shim exited after linger timeout, sockets removed
PASS agent dir of 139 bytes works via short socket
PASS long runtime dir refused: error: socket path /tmp/.../zzzz.../s/lr.sock > 103 bytes
PASS group/world-accessible runtime dir refused: error: /tmp/.../open must be a 0700 directory owned by us
RSS shim idle=1488 KiB, shim a after 2 MiB record (streaming)=1692 KiB (peak VmHWM 5528 KiB), fake harness=50040 KiB
PASS no stray processes (0)
RESULT: ALL PASSED
```

Abridged: lines the script prints separately are joined with `/`, and 6 passing lines (no gap/dup, agent_settled, launcher killed, LF write rejected, b shutdown/gone) are omitted. **Not tested:** rejecting a peer with a different uid (needs a second account or root).

## Numbers

| | Node S2 | Rust S2b |
|---|---|---|
| Idle RSS | 51 MB | **1.5–1.6 MB** |
| RSS after relaying a 2 MiB record | 59 MB | 1.7 MB (peak 5.5–5.8 MB while holding the line plus record copy) |
| Binary | Node runtime | 577 KB static Rust (dynamic libc only) |

**Load test** (`yes … | head -3000000`, 3M 64-byte records, 182 MiB, no client): ingest 4.7 s (~640k records/s at one `write` per record), peak RSS 1.8 MB; full replay to one client 1.17 s.

## S2c: terminal scopes (systemd 258, Fedora 43)

| Launch context | Event | Shim and child |
|---|---|---|
| `systemd-run --user --scope` (KillMode=control-group) | `systemctl --user stop <scope>` | **killed**. No exit.json and a stale socket, so the agent reads as `interrupted`. |
| same | SIGHUP+SIGKILL to the scope's launcher only | **survive**. The scope stays active until the shim leaves, then goes inactive. |
| `systemd-run --user` *service* | main process killed -9 | **killed** (unit failed) |
| same | main process exits 0 ("terminal closed cleanly") | **killed** (unit inactive) |

`setsid` does not change cgroup membership, so a detached process stays inside whatever unit launched it.

**Real-world risk.** GNOME/KDE put apps such as kitty in `app-*-kitty-*.scope`; when kitty exits, the scope normally lingers while children remain (row 2: survives). Launchers that run apps as *services* (some uwsm, app2unit and `systemd-run` setups) match rows 3–4: agents die when the terminal closes. Logout without linger stops `user@.service` and kills everything, which §4 already accepts.

**This machine** has no desktop session to inspect: no kitty is running, and we are in `session-680.scope` (sshd, KillUserProcesses=no, Linger=yes). The owner needs to run `cat /proc/$(pgrep -x kitty | head -1)/cgroup` on each desktop. A `.scope` means low risk; a `.service` means the agents will die with the terminal.

**macOS** has no cgroup equivalent. A setsid'd child of Kitty.app is reparented to launchd and is not reaped on app quit. This is plausible but unverified (it needs a Mac).

**Portable options: none.** cgroups can be escaped only through systemd, by spawning demid and the shims via `systemd-run --user --scope` / `StartTransientUnit`, which is Linux-only. The alternatives are to accept the risk and document a `.scope` launcher, or to tell users to start `demi daemon` from a non-scoped context. These are **owner decisions**.

## Portability inventory

**macOS compile check.** `cargo check --target {aarch64,x86_64}-apple-darwin` passes for the shim, and clippy passes with `-D warnings`. The source has zero `cfg` attributes.

**`portcheck/`.** This crate (notify-rust 4.18, arboard 3.7, etcetera 0.10, with no cfg) checks on both Apple targets. It needs `CC_<target>=portcheck/fake-apple-cc.sh`: `mac-notification-sys` compiles Objective-C in `build.rs`, which can't be cross-compiled from Linux, so the ObjC half is unverified.

| Need | Portable API/crate | cfg(target_os)? | Residual risk |
|---|---|---|---|
| Detach | `nix::unistd::{fork,setsid}` (POSIX) | no | fork before the runtime exists (done); `posix_spawn` not needed |
| Lifetime lock | `nix::fcntl::Flock` (flock(2)) | no | flock on NFS home dirs is weak; state is local by default |
| Child process group / signals | `std` `CommandExt::process_group`, `nix::sys::signal::{kill,killpg}` | no | grandchildren that `setsid` themselves escape the group |
| Peer credentials | `tokio::net::UnixStream::peer_cred()` (wraps SO_PEERCRED / getpeereid) | no (in our code) | std's `peer_cred` is still unstable; nix would force a cfg |
| CLOEXEC pipe | `std::io::pipe` (Rust 1.87+) | no | `nix::unistd::pipe2` is not on Apple targets, so avoid it |
| Socket path limit | one 103-byte limit, `/tmp/demi-$UID/s/<id>.sock` | no | tmp cleaners: Fedora `q /tmp 10d` should skip live sockets (systemd-tmpfiles consults `/proc/net/unix`; not tested); macOS `periodic` clean-tmps behaviour on sockets is unverified |
| Notifications | `notify-rust` (zbus on Linux, mac-notification-sys on macOS) | no | macOS needs Xcode CLT to build; notifications from a detached CLI use a borrowed bundle id; Linux demid needs `DBUS_SESSION_BUS_ADDRESS` (§14 #16) |
| Clipboard | `arboard` | no | the TUI should own it; a Wayland clipboard from a headless demid is unreliable |
| Config/data dirs | `etcetera::base_strategy::Xdg` (`~/.config`, `~/.local/state` on both) | no | do **not** use `dirs`, which returns `~/Library` on macOS |
| kitty tabs | `kitty @ launch --type=tab` via `std::process::Command` | no | needs `allow_remote_control` plus `listen_on`; `KITTY_LISTEN_ON` |
| zmx | external binary (0.8.1 installed here; socket dir `$XDG_RUNTIME_DIR/zmx`) | no | macOS build and socket dir unverified (§14 #4); zmx's own daemon has the same S2c cgroup exposure |
| Survival of terminal scope | none portable | **would need Linux-only systemd-run** | owner decision |

## Owner decisions needed

1. **S2c.** Choose: (a) accept and document "launch kitty in a scope"; (b) add a Linux-only `systemd-run --user --scope` wrapper for demid and shims when a user manager exists (an OS-specific branch); (c) require starting demid outside the terminal's unit. Recommendation: (a) now; revisit if the owner's desktops report `.service`.
2. **macOS.** Owner hardware is needed to run `test.mjs` once and confirm notify-rust's ObjC build, launchd reparenting and zmx. This cannot be done from Linux.

## Proposed changes to DESIGN §4

- **Detach row.** "The shim `fork`s itself; the parent returns `ready …`/`error` over a CLOEXEC pipe." `posix_spawn`/`POSIX_SPAWN_SETSID` is unnecessary; drop it.
- **Socket row.** Bind only `<runtime>/s/<id>.sock` (drop the redundant `agentDir/shim.sock`); one 103-byte limit on both OSes; name the peer check as tokio `peer_cred()` rather than two OS calls.
- **Exit row.** Add "if grandchildren hold stdout open after the child exits, finalize after a 5 s grace and stop logging." The spike does this; without it, exit could hang forever.
- **Signal.** `signal{group:true}` stays valid after child exit, because the pgid can't be reused while members live. A single-pid signal is refused after exit.
- **Detachment paragraph.** Replace "Unverified" with the S2c table: a scope stop or service exit kills the agents; launcher death alone does not. It is an owner decision.
- **Child environment.** The shim must restore umask and SIGHUP for the harness, and all shim fds must be CLOEXEC (otherwise an orphaned harness holds `shim.lock`).
