# M1 attach host contract

CLI/TUI integration:

1. `hello` as usual; capability `attach.pi.zmx` advertises this implementation.
2. `attach.begin {"id":"…", "force":false}`. This **waits** for idle by default,
   including any queued prompt not yet reflected by `agent_start`. Dialogs remain
   answerable through `requests.respond` while waiting, and `agents.interrupt`
   is accepted until stdin closes: it is the user's "stop waiting" and sends
   the same ordered cancel-dialogs / clear-queue / abort sequence that
   `force:true` sends up front (and returns the cleared queue, `{cleared}`).
   Other writer commands are refused throughout release, attach, and RPC return.
   Begin is refused for a `failed` agent, with its first reason line
   (`<name> failed: <reason>; `demi send` or `demi resume` relaunches it, then
   attach`, or, when its workspace failed or was forgotten, `…; its workspace is
   <state>, so `demi remove <name>` and dispatch it again`); its lifecycle and
   reason stay untouched.
3. Result (camelCase exactly):
   ```json
   {"leaseId":"…", "argv":["zmx","attach","demi-ID-LEASE"],
    "cwd":"/workspace", "env":{"ZMX_DIR":"/tmp/demi-UID/zmx"},
    "unsetEnv":["ZMX_SESSION"], "zmxSession":"demi-ID-LEASE"}
   ```
   Suspend the UI (leave alt screen/raw mode/keyboard flags), execute `argv`
   directly, set `cwd`, merge `env`, **remove** each `unsetEnv` key, and inherit
   terminal stdin/stdout/stderr. Always restore the UI, even if the command fails.
   Command prefixes can contain test/install wrapper arguments: do not assume
   argv is exactly three elements and do not shell-join it.
4. After the foreground client returns, call
   `attach.end {"id":"…", "leaseId":"…"}`. This is a detach notification/status
   check, **not** a writer release. Ctrl-\\ detaches without ending Pi. A still-live
   session remains `attached`; calling begin again returns the same lease/command.
   An old/unknown leaseId is refused, so a late client cannot release a new lease.
   `attach.end` refreshes status through the daemon's normal watch path. A
   confirmed return reports `resuming` (or `completed`); an unproved return
   retains the lease with a notice.
5. `attach.status {"id":"…"}` returns null before any attach, otherwise
   `{leaseId,state,zmxSession,startedAt,notice?}`. States are `releasing`,
   `attached`, `resuming`, `completed`, `failed`. `startedAt` is Unix milliseconds.
   The daemon watches zmx even if the client disconnects. On `completed`, reload
   the relevant `transcript.get` page: hydration appends the entries saved
   after the lease's `since` entry, or the whole session if nothing was saved
   before the attach. A branch change within the session appends after a
   notice. This is a hydration snapshot, not a stream of message chunks. Show
   `notice` (e.g. an unproved exit or missing exit details).

A second begin during release/return is refused; the first request owns the
handoff. While waiting the refusal names the cancel (`an attach to <name> is
already waiting for its turn to settle; run `demi attach --release <name>` to
cancel it`); while returning it says to retry (`<name> is returning from an
attach; …`). Disconnecting the first request does not cancel the persisted
intent.

`attach.release {"id":"…"}` (`demi attach --release <agent>`) does two things:
- **Cancel a pending wait.** While the lease is `releasing` and the RPC
  harness's stdin is still open, release ends the lease `failed` with the notice
  "attach cancelled by the owner before the turn settled"; the agent keeps
  running, its turn untouched. Once stdin has closed it refuses: `too late to
  cancel: the turn settled and the handoff is under way`.
- **End a stuck lease.** It is refused while `shim.lock` is held or zmx lists
  the session. A zmx probe error alone does not block manual release, but the
  daemon must revoke the exact generation and prove under `shim.lock` that
  Pi never started or was reaped. Without proof, release is refused and all
  writer commands stay blocked. Otherwise the lease becomes `failed` with a
  notice and the worker `parked` (director `stopped`); it does not start RPC.

The CLI prints `<name>: lease released; <running|parked>`.

The CLI (`crates/demi/src/attach.rs`) and the TUI share this flow and its
outcome messages. When begin will actually wait, the CLI first prints to stderr
`waiting for <name>'s turn to finish before attaching (Ctrl+C to cancel; --force
interrupts instead)`, or, for an agent waiting on an open question, that it
attaches once the question is answered (`demi inbox`, `demi answer` or the TUI)
and the turn finishes. During the wait, Ctrl+C, a hangup or SIGTERM cancels the
handoff through `attach.release` and the CLI exits 1 with `attach cancelled;
<name> is <state> under Demi`. If it is too late to cancel, Ctrl+C prints `too
late to cancel; attaching now` and attaches normally; a hangup or SIGTERM exits
with a `demi attach <name>` hint instead. If the cancel can't reach demid at all,
Ctrl+C says so and keeps waiting (press it again to retry); a hangup or SIGTERM
exits with the error. The cancel is keyed by agent, not lease, so in principle
it can cancel another client's wait on the same agent; the "no lease yet, retry"
branch is untested.
Until the zmx client returns, SIGINT only sets a flag in the CLI (the client
itself gets the default disposition), so `attach.end` always runs and a Ctrl+C
never leaves a hidden attached Pi. The TUI runs `attach.begin` on its own connection and thread,
so pushed updates, hydration, the inbox and Ctrl+C keep working while it waits; its
status line reads `attach: waiting for <agent>'s turn to settle — ctrl+c
interrupts it`. Quitting the TUI (`q`) during that wait drops the begin
connection but not the intent: the lease stays `releasing`, and the daemon
carries on. Once the turn settles it creates the agent's zmx session (state
`attached`) with no client, and a later `demi attach`/`space a` returns that
same lease. Before then a new begin reports the handoff in progress. This
continues only while the daemon lives: a restart during release fails the
handoff instead of waiting or creating a zmx session. In the TUI, Ctrl+C during a
`space a` wait interrupts the *selected* agent (not necessarily the one being
attached); cancel a TUI wait with `demi attach --release <agent>`.

## Process and durability boundary

The registry's additive `attach_leases` table retains every interval as JSON.
Intent is committed before interrupt/EOF/zmx. Pi handles RPC commands
asynchronously: `get_state` can report idle while a preceding prompt awaits an
input handler or authentication. Every logged prompt must first receive its own
correlated success/error receipt (`started`, `queued`, and `handled` all resolve
preflight, not run completion). Neither an idle state response nor an unrelated
`agent_settled` clears unresolved prompt IDs. Release then requires an idle
`get_state` sample requested **after** those receipts and the last run edge;
earlier outstanding samples are invalidated, and no `get_state` is sent while
any prompt receipt is outstanding. A missing receipt retains the lease
rather than discarding unaccepted work through EOF. RPC stdout drains through
its supervisor; attach waits for writer exit proof before reading the session
and authorizing the TUI.

Under the shared flock `agents/ID/shim.lock`, the daemon durably arms
`attach.LEASE.authority` (`armed`) for a unique lease. It persists `attached`
before calling zmx; a persisted `releasing` has never issued a create call.
The daemon creates `zmx attach --labels demi_agent=ID NAME DEMI attach-exec
--lock AGENTDIR/shim.lock --exit AGENTDIR/attach.LEASE.exit --authority
AGENTDIR/attach.LEASE.authority -- PI_ARGV…`, with null stdin and no shell.
Every zmx call has private `ZMX_DIR` and removes inherited `ZMX_SESSION`.
The host attaches to the already-created session. Asynchronous, timeout-bounded
`zmx list` probes watch for exit; the daemon does not use `zmx wait`.

The helper takes the same flock non-blocking and checks that exact one-shot
authority. Before spawning Pi it durably records `attach-LEASE` as the common
writer's may-start generation. It holds the lock through proof: either the
spawn failed (`NoSpawn`), or it waited and reaped Pi (`Reaped`). The optional
`attach.LEASE.exit` JSON (`code`, `signal`) provides diagnostics, not writer
proof. zmx's client exit code is not Pi's. No PID/PGID is used as an exit proof
or saved to signal later.

Pi inherits zmx's terminal FDs and foreground group with unblocked, default
SIGINT/SIGQUIT/SIGHUP; the helper ignores those three signals through wait and
proof. Neither Pi nor its tools inherit the flock FD. If the helper dies, the
kernel releases the flock but the common may-start record blocks replacements
until positively resolved. This is coordination, not a security or sandbox
guarantee.

A live attached zmx session retains its lease across daemon restart; send and
resume cannot compete. If zmx doesn't list the session, the watcher takes the
flock (a held lock defers the decision) and durably revokes the exact
lease's authority. A late helper must recheck it under the same flock and
refuses to start. The result then depends on what is proved:

- Authority was still `armed` and there was no may-start for that lease, or
  the helper recorded `NoSpawn`: the lease fails without starting RPC.
- The helper recorded `Reaped`: the daemon starts **idle** RPC on the original
  session and hydrates through `get_entries` with the lease's `since`.
- The helper may have started once but didn't prove exit: the lease remains
  `attached` with a notice, even if the lock is free. A legacy exit-details
  file alone is not proof; upgrade from a quiescent runtime.

Probe errors retain the lease for the background watcher. A create error or
lost reply cannot clear an already-armed lease: it is watched by the same
name and proof rules. Daemon death during `releasing` or `resuming` fails the
interrupted handoff, with no new prompt or zmx process. After a completed
attach, history replay uses the journaled hydration at its original
boundary; it does not issue another hydration request.

## Session truth and hydration

Demi always continues the session it launched. Switching sessions while attached (`/new`,
`/resume`, `/fork`, `/clone`) is unsupported: that work stays in Pi's files but
is not shown, the agent's `SessionRef` never changes, and the next RPC launch
reopens Demi's own `--session` file. Demi never edits the session tree.

Once the headless writer has been reaped and before the TUI starts,
`Harness::entry_tail` reads the id of the session file's last complete entry
into the persisted lease as `since`. On return Demi sends `get_entries{since}`
and appends the branch suffix; with nothing saved before the attach it sends a
full `get_entries` and appends the whole branch. `demi_adapters::pi::hydrate_entries`
walks the raw parent chain from `leafId` (keeping pre-compaction messages and
compaction markers) with stable `pi:<entry-id>` ids. If the walk does not reach
`since`, the user navigated and typed in the TUI: the new branch is appended
after a "branch changed in Pi" notice. `Entry not found` fails the lease with
that notice. Only a Resuming lease hydrates; park/send relaunches do not.

This is display-only: nothing hydrated goes back into Pi context. The logged
request alone says what to append (with `since` the suffix, without it the
whole branch), so log replay and `transcript.get` paging rebuild the same
display without a new read.

The Pi pieces (argv, idle and receipt gating, hydration) live in
`demi_adapters::pi::{PiHarness, PiDriver}` behind the neutral
`demi_adapters::driver::{Harness, Driver}`; demid keeps the lease, zmx, the
lock-holding helper command and Demi's identity env.

Overrides: `DEMI_PI_COMMAND` and `DEMI_ZMX_COMMAND` are JSON argv arrays.
Empty command prefixes are refused by launchers.

Static contract check for the receipt fix: installed Pi 1.2.0
`docs/{rpc,rpc-commands,json}.md`, `dist/modes/rpc/rpc-mode.js` (prompt response
at preflight completion; independent `void handleInputLine` dispatch), and
`dist/core/agent-session.js` (`prompt` awaits input/auth before `_startRun`).
No installed Pi process was launched for this check.

## Evidence and remaining limits

The attach integration suites use a scripted zmx fixture and exact Pi wire
exchanges in a temporary runtime. The attach and helper unit tests exercise flock contention, durable
revocation before a late start, a missing proof after may-start, a reaped
return, a failed spawn, and rejection of duplicate helper invocations. The
CLI PTY test checks inherited terminal FDs and the foreground process group,
and that Ctrl+C reaches the child while the helper survives to write proof.

No live Pi/zmx or macOS run was done for this change. Default terminal signal
handling depends on zmx providing the foreground group; the helper does not
move groups or claim the terminal. If the host runs `zmx attach NAME` after
that name disappears, behavior (including whether zmx starts its default
shell) is zmx's; it cannot authorize another Pi writer. No automatic recovery
is attempted for a killed helper with unproved exit. Queued messages cleared
by `force` are dropped (only `agents.interrupt` returns them). A hung Pi shutdown
retains the lease rather than killing a default-wait turn on a timer. The
attached transcript is paused until exit/rehydration. Images are outside M1
hydration; work done in another session after a switch is not shown.
