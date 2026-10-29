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
   `attach.end` checks zmx and the lock itself before answering, so after Pi
   exits it reports `resuming` (or `completed`), never a stale `attached`.
5. `attach.status {"id":"…"}` returns null before any attach, otherwise
   `{leaseId,state,zmxSession,startedAt,notice?}`. States are `releasing`,
   `attached`, `resuming`, `completed`, `failed`. `startedAt` is Unix milliseconds.
   The daemon watches zmx even if the client disconnects. On `completed`, reload
   the relevant `transcript.get` page: hydration appends the entries saved
   after the lease's `since` entry, or the whole session if nothing was saved
   before the attach. A branch change within the session appends after a
   notice. This is a hydration snapshot, not a stream of message chunks. Show
   `notice` (a missing exit receipt, or recovery).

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
- **End a stuck lease.** It is refused while `shim.lock` is held (an RPC shim or
  the interactive helper: "if Pi is attached, quit it from `demi attach <name>`,
  otherwise the handoff is still finishing: retry in a moment") or while zmx
  lists the session; a zmx probe error alone does not block it. Otherwise the
  lease becomes `failed` with a notice and the agent `parked`; a later send
  relaunches it.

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
same lease. Before then a new begin reports the handoff in progress. A demid
restart does not change this: the restarted daemon replays the live launch and
keeps waiting under the persisted lease, closing stdin only once the turn is
confirmed idle. The TUI prints this on exit. In the TUI, Ctrl+C during a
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
rather than discarding unaccepted work through EOF. RPC stdout drains through the
shim, then the child exits and the shim releases its lifetime lock before the TUI
starts.
The daemon creates `zmx attach --labels demi_agent=ID NAME DEMI attach-exec
--lock AGENTDIR/shim.lock --exit AGENTDIR/attach.LEASE.exit -- PI_ARGV…` with
null stdin and no shell; every zmx call has private `ZMX_DIR` and removes
inherited `ZMX_SESSION`. The host only attaches to the already-created session.
No `zmx wait` blocks a Tokio thread: asynchronous, timeout-bounded `zmx list`
probes watch for exit.

Writer exclusivity is one flock, `agents/ID/shim.lock` (owner decision B). The
RPC shim holds it for its whole life; `demi attach-exec` takes it
non-blocking before starting interactive Pi (exit 125, Pi never started, if it
is held) and keeps it until Pi exits. Pi runs as a foreground child in the
helper's process group with default SIGINT/SIGQUIT/SIGHUP; the helper ignores
those while it waits, then atomically writes `{"code":…,"signal":…}` to the
receipt. zmx's client exit code is not the interactive process's exit code. The
lock fd is close-on-exec (as in the shim), so Pi's own children never hold it.
The kernel releases the lock when the helper dies, so a crash leaves nothing to
judge or remove by hand. This closes the late-create race after daemon death or
a zmx timeout: whichever of the RPC shim and the helper locks first runs, the
other refuses. While a lease is `attached`, a held lock belongs to the helper,
so the daemon never mistakes it for a live RPC shim. This is coordination, not a
security or sandbox guarantee.

On restart:
- a live attached zmx session retains the lease; send/resume cannot compete;
- an exit receipt starts **idle** RPC on the same session, and hydrates via
  `get_entries` with the lease's `since`; there is no task replay or resume message;
- a release interrupted by daemon death keeps waiting for idle (it never closes
  stdin on a busy agent), then creates the zmx session with no client;
- a missing zmx session with the lock free ends the attach like a receipt does,
  with a notice if the receipt is missing; a held lock retains the lease;
- probe errors retain the lease. A failed create is retryable with begin. If its
  late-created session now exists, begin recovers that exact lease/name.
- a daemon death during RPC return reconciles a surviving shim; otherwise it
  leaves the agent parked for an explicit send/resume;
- after a completed attach, replay applies the logged hydration snapshot at its
  original boundary, then all subsequent streaming deltas. Restart does **not**
  read again; only a Resuming lease hydrates.

## Session truth and hydration

Pi launches load no extension: M1 ships no bridge code. Demi always
continues the session it launched. Switching sessions while attached (`/new`,
`/resume`, `/fork`, `/clone`) is unsupported: that work stays in Pi's files but
is not shown, the agent's `SessionRef` never changes, and the next RPC launch
reopens Demi's own `--session` file. Demi never edits the session tree.

Once the RPC shim has exited and before the TUI starts,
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

Overrides: `DEMI_PI_COMMAND`, `DEMI_SHIM_COMMAND`, `DEMI_ZMX_COMMAND` are JSON
argv arrays. Empty command prefixes are refused by launchers. No real Pi was
launched during implementation.

Static contract check for the receipt fix: installed Pi 1.2.0
`docs/{rpc,rpc-commands,json}.md`, `dist/modes/rpc/rpc-mode.js` (prompt response
at preflight completion; independent `void handleInputLine` dispatch), and
`dist/core/agent-session.js` (`prompt` awaits input/auth before `_startRun`).
No installed Pi process was launched for this check.

## Evidence and remaining limits

Acceptance tests in `crates/demi-it/tests/attach.rs` run real demid, shim, and
scripted fake Pi under temp HOME, plus a Python fake zmx/interactive host. They
cover continuity/no replay, detach/re-attach, all competing writer commands,
restart while attached and exit while down, restart during release, default wait
and answerable dialogs, force cancellation, recoverable create/probe failure,
a session switch that is not followed, private zmx env, persisted intent, a
late failed create locked out by an RPC writer,
`restart_during_release_keeps_waiting_under_the_persisted_lease`,
`interrupt_ends_a_default_attach_wait`, and
`attach_end_reports_the_exit_and_release_ends_a_stuck_lease` (receipt code,
fresh `attach.end`, release refused under the lock, release of a lease stuck on
zmx probe errors). The fake interactive Pi asserts that `shim.lock` is held and
that SIGINT has its default disposition. The helper's unit test checks signal
and non-zero receipts and refusal under an existing flock. The three CLI attach
tests include a PTY launching `attach-exec` from ignored terminal signals: the
child has terminal stdin/stdout/stderr, stays in the foreground process group,
and terminal Ctrl+C kills the child while the helper survives to atomically
write its SIGINT receipt. The daemon integration tests cover non-zero exit
while demid is down, explicit resume with context, clean idle exit, signal exit,
send-with-resume context, and queue return. CLI tests verify printed queue/reason
and that a no-op stop reports the actual lifecycle, not `parked`. Ticket 26 adds
`cli_attach.rs` tests for the waiting line, cancelling a wait by Ctrl+C or
hangup, a too-late Ctrl+C that still attaches, `--release` cancelling a
wait, and the refusal for failed agents.

Limitations: no real Pi/zmx or Mac run (owner dogfood, ticket 13).
`demi attach-exec` has not run under real zmx yet. If the helper is killed
while Pi keeps running (it ignores the terminal signals, so only an explicit
kill does this), the lock is free while Pi still writes, as with a killed RPC
shim. Queued messages cleared by `force` are dropped (only `agents.interrupt`
returns them).
The attached transcript is paused until exit/rehydration (owner, Round 7: live
tailing dropped). Images/custom Pi message forms are outside M1 hydration. Work
done in another session after a switch while attached is not shown
(unsupported). A hung Pi shutdown retains the lease rather than killing a default-wait
turn on a timer. A demid restart after stdin closed can let a cancel succeed
while the harness exits; the agent then ends `exited` or `interrupted` rather
than attached. `SpawnSpec.profile`, `.mcp` and `.limits` are rejected until M2
(ticket 23); attach adds no director/dispatch tools, Claude handling, or trust
configuration.
