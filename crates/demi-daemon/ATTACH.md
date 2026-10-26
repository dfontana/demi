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
   the relevant `transcript.get` page: for the same saved session, hydration
   normally appends entries after the saved `since` entry; a session switch or
   missing baseline appends the whole session after a "new session" notice,
   keeping the earlier display. A branch change
   within the same session can append after a notice. This is a hydration
   snapshot, not a stream of message chunks. Show `notice` (session drift,
   missing trace, or recovery).

A second begin during release/return is refused; the first request owns the
handoff. Disconnecting that request does not cancel the persisted intent.
`attach.release {"id":"…"}` (`demi attach --release <agent>`) is the owner's
escape hatch for a stuck lease. It is refused while `shim.lock` is held (an RPC
shim, or the interactive helper) or while zmx lists the session; a zmx probe
error alone does not block it. Otherwise the lease becomes `failed` with a
notice and the agent `parked`; a later send relaunches it.

The CLI (`crates/demi/src/attach.rs`) and the TUI share this flow and its
outcome messages. The TUI runs `attach.begin` on its own connection and thread,
so pushed updates, hydration, the inbox and Ctrl+C keep working while it waits; its
status line reads `attach: waiting for <agent>'s turn to settle — ctrl+c
interrupts it`. Quitting the TUI (`q`) during that wait drops the begin
connection but not the intent: the lease stays `releasing`, and the daemon
carries on. Once the turn settles it creates the agent's zmx session (state
`attached`) with no client, and a later `demi attach`/`space a` returns that
same lease. Before then a new begin reports the handoff in progress. A demid
restart does not change this: the restarted daemon replays the live launch and
keeps waiting under the persisted lease, closing stdin only once the turn is
confirmed idle. The TUI prints this on exit.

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
- an exit receipt settles drift, starts **idle** RPC, and hydrates via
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

## Pi bridge, session truth, and installation

Every RPC and interactive Pi launch includes `--extension PATH`. Without an
explicit `DEMI_BRIDGE_PATH` (absolute file), the binary installs its embedded
`bridge/index.ts` under the private state directory, atomically and without
`~/.pi` configuration changes. No source checkout or Node tooling is required at
runtime beyond Pi's own runtime. Rust owns the schema; `bridge/generate.mjs`
generates the bridge's selected TypeScript types from it.

The bridge only records session start/shutdown events. An inherited
`DEMI_SESSION_TRACE_OWNER` PID marker keeps Pi-spawned children from polluting the
parent's trace; daemon launch plans reset that marker. It obtains the active
file from `ctx.sessionManager.getSessionFile()` (not an assumed event field).
Last usable saved session_start wins, even outside Demi's session directory;
unsaved /new starts are skipped. Thus A → saved clone B → unsaved /new C returns
to B, not A, and reports that the latest session was not saved. With no usable
trace, fallback selects the newest saved message-bearing file modified since
attach inside that agent's session dir and warns. Torn/malformed trace lines are
ignored. Demi never edits the session tree. Once the RPC shim has exited and
before the TUI starts, `Harness::entry_tail` reads the id of the session file's
last complete entry into the persisted lease as `since`. On return, if the
settled session is still the original, Demi sends `get_entries{since}` and
appends the branch suffix; otherwise (or with nothing saved) it sends a full
`get_entries` and appends it after a "new session" notice (ticket 23). `demi_adapters::pi::hydrate_entries`
walks the raw parent chain from `leafId` (keeping pre-compaction messages and
compaction markers) with stable `pi:<entry-id>` ids. If the walk does not reach
`since`, the user navigated and typed in the TUI: the new branch is appended
after a "branch changed in Pi" notice. `Entry not found` fails the lease with
that notice. Only a Resuming lease hydrates; park/send relaunches do not.

This is display-only: nothing hydrated goes back into Pi context. The logged
request alone says how to apply the answer (with `since` the suffix, without
it the marker and whole session; both append), so log replay and
`transcript.get` paging rebuild the same display without a new read. Without
`since` the marker is shown even when the session did not change but nothing
was saved before the attach.

The Pi pieces (argv, bridge install, idle and receipt gating, hydration, drift
settlement) live in `demi_adapters::pi::{PiHarness, PiDriver}` behind the
neutral `demi_adapters::driver::{Harness, Driver}`; demid keeps the lease, zmx,
the lock-holding helper command and Demi's identity env.

Overrides: `DEMI_PI_COMMAND`, `DEMI_SHIM_COMMAND`, `DEMI_ZMX_COMMAND` are JSON
argv arrays; `DEMI_BRIDGE_PATH` selects an explicit hook. Empty command prefixes
are refused by launchers. No real Pi was launched during implementation.

Static contract check for the receipt fix: installed Pi 1.2.0
`docs/{rpc,rpc-commands,json}.md`, `dist/modes/rpc/rpc-mode.js` (prompt response
at preflight completion; independent `void handleInputLine` dispatch), and
`dist/core/agent-session.js` (`prompt` awaits input/auth before `_startRun`).
No installed Pi process was launched for this check.

## Evidence and remaining limits

Final integrated tickets 16/18 validation (Linux, Rust 1.96.1):
`cargo fmt --all -- --check`, strict workspace/all-target Clippy, and
`cargo test --workspace --locked` pass: 341 tests, 0 failed, 0 ignored.
Bridge generated types are current; `npm test` passes 3/3 and the host API
TypeScript check passes (Pi 1.2.0 **types only**). No packages were fetched.
Tests/probes used disposable absolute cwd and temporary HOME/XDG/runtime/JJ_CONFIG;
build/test scratch used a separate TMPDIR. No real Pi/zmx/provider or owner state
was used. The final independent Sol xhigh adversarial review of
16/18 and fake-harness owner CLI/TUI journey found no remaining P1/P2 findings.
The [recovery readiness audit](../../docs/audit-m1/6-recovery-readiness.md)
records model selection, evidence, size-target limitations and remaining gates.

Acceptance tests in `crates/demi-it/tests/attach.rs` run real demid, shim, and
scripted fake Pi under temp HOME, plus a Python fake zmx/interactive host. They
cover continuity/no replay, detach/re-attach, all competing writer commands,
restart while attached and exit while down, restart during release, default wait
and answerable dialogs, force cancellation, recoverable create/probe failure,
trace drift outside D and unsaved /new, extension loading, private zmx env,
persisted intent, and a late failed create locked out by an RPC writer.
Ticket 18 adds `restart_during_release_keeps_waiting_under_the_persisted_lease`
(replacing the test that asserted the park) and
`attach_end_reports_the_exit_and_release_ends_a_stuck_lease` (receipt code,
fresh `attach.end`, release refused under the lock, release of a lease stuck on
zmx probe errors). The fake interactive Pi asserts that `shim.lock` is held and
that SIGINT has its default disposition. The helper's unit test checks signal
and non-zero receipts and refusal under an existing flock. The three CLI attach
tests include a PTY launching `attach-exec` from ignored terminal signals: the
child has terminal stdin/stdout/stderr, stays in the foreground process group,
and terminal Ctrl+C kills the child while the helper survives to atomically
write its SIGINT receipt. The 12 daemon integration tests include non-zero exit
while demid is down, explicit resume with context, clean idle exit, signal exit,
send-with-resume context, and queue return. CLI tests verify printed queue/reason
and that a no-op stop reports the actual lifecycle, not `parked`.

A separate built CLI/TUI journey dispatched three fake workers, answered a
question, restored cleared queue text alongside an existing TUI draft, restarted
demid during an attach wait, detached/re-attached, refused release of a live
helper, quit the interactive host (fresh `attach.end`), killed a busy fake,
inspected its reason/stderr in `ls`, explicitly resumed with context, then parked
all workers and stopped demid. The waiting client loses its connection on daemon
restart; after the turn settles, another attach reaches the same lease.

Second-review fixes add `interrupt_ends_a_default_attach_wait` and tighten
`async_prompt_preflight_must_finish_before_attach_releases_stdin` to require no
`get_state` before the prompt receipt.

Limitations: no real Pi/zmx or Mac run (owner authorization/dogfood still needed).
`demi attach-exec` has not run under real zmx yet. If the helper is killed
while Pi keeps running (it ignores the terminal signals, so only an explicit
kill does this), the lock is free while Pi still writes, as with a killed RPC
shim. Queued messages cleared by `force` are dropped (only `agents.interrupt`
returns them).
The attached transcript is frozen until exit/rehydration; live message-granularity
session tailing is not implemented. Images/custom Pi message forms are outside
M1 hydration. Drift fallback cannot discover an outside-D /resume without the
trace. A hung Pi shutdown retains the lease rather than killing a default-wait
turn on a timer. `SpawnSpec.profile`, `.mcp` and `.limits` remain accepted but
ignored; attach adds no director/dispatch tools, Claude handling, or trust
configuration.
