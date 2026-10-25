# M1 attach host contract

CLI/TUI integration:

1. `hello` as usual; capability `attach.pi.zmx` advertises this implementation.
2. `attach.begin {"id":"…", "force":false}`. This **waits** for idle by default,
   including any queued prompt not yet reflected by `agent_start`. Dialogs remain
   answerable through `requests.respond` while waiting, and `agents.interrupt`
   is accepted until stdin closes: it is the user's "stop waiting" and sends
   the same ordered cancel-dialogs / clear-queue / abort sequence that
   `force:true` sends up front. Other writer commands are refused throughout
   release, attach, and RPC return.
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
5. `attach.status {"id":"…"}` returns null before any attach, otherwise
   `{leaseId,state,zmxSession,startedAt,notice?}`. States are `releasing`,
   `attached`, `resuming`, `completed`, `failed`. `startedAt` is Unix milliseconds.
   The daemon watches zmx even if the client disconnects. On `completed`, reload
   `transcript.get`: hydration replaces the branch snapshot, not a stream of new
   message chunks. Show `notice` (session drift, missing trace, or recovery).

A second begin during release/return is refused; the first request owns the
handoff. Disconnecting that request does not cancel the persisted intent.
`attach.end` can briefly report an old state until the next watch tick (250 ms).

The CLI (`crates/demi/src/attach.rs`) and the TUI share this flow and its
outcome messages. The TUI runs `attach.begin` on its own connection and thread,
so polling, hydration, the inbox and Ctrl+C keep working while it waits; its
status line reads `attach: waiting for <agent>'s turn to settle — ctrl+c
interrupts it`. Quitting the TUI (`q`) during that wait drops the begin
connection but not the intent: the lease stays `releasing`, and the daemon
carries on. Once the turn settles it creates the agent's zmx session (state
`attached`) with no client, and a later `demi attach`/`space a` returns that
same lease. Before then a new begin reports the handoff in progress; if demid
restarts first, the lease fails and the agent parks (send/resume or a new
attach recovers it). The TUI prints this on exit.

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
The daemon creates `zmx attach --labels demi_agent=ID NAME sh -c WRAPPER` with
null stdin; every zmx call has private `ZMX_DIR` and removes inherited
`ZMX_SESSION`. The host only attaches to the already-created session. No `zmx
wait` blocks a Tokio thread: asynchronous, timeout-bounded `zmx list` probes watch
for exit. The POSIX shell wrapper atomically publishes an exit receipt; zmx's
client exit code is not the interactive process's exit code.

`agents/ID/writer/` is an atomic-mkdir cross-process fence shared by RPC launch
and the interactive shell. This closes the late-create race after daemon death
or a zmx timeout: only one launcher can acquire it. Known stale owners are
reclaimed only after an RPC exit receipt or both interactive wrapper/child PIDs
are gone. PID reuse, a partial fence, or a surviving child is deliberately
fail-closed. The error names the fence; an owner can inspect it and remove it
**only after independently establishing that no writer remains**. Demi never
silently removes uncertain ownership. This is coordination, not a security or
sandbox guarantee.

On restart:
- a live attached zmx session retains the lease; send/resume cannot compete;
- an exit receipt settles drift, starts **idle** RPC, and hydrates via
  `get_entries` with the lease's `since`; there is no task replay or resume message;
- a release interrupted by daemon death parks rather than starting a TUI;
- a missing zmx session without a receipt parks without automatic RPC launch,
  unless an uncertain/live fence requires retaining the lease;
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
`get_entries` and replaces the display. `demi_adapters::pi::hydrate_entries`
walks the raw parent chain from `leafId` (keeping pre-compaction messages and
compaction markers) with stable `pi:<entry-id>` ids. If the walk does not reach
`since`, the user navigated and typed in the TUI: the new branch is appended
after a "branch changed in Pi" notice. `Entry not found` fails the lease with
that notice. Only a Resuming lease hydrates; park/send relaunches do not.

This is display-only: nothing hydrated goes back into Pi context. The logged
request alone says how to apply the answer (with `since` append, without it
reset), so log replay rebuilds the same display without a new read.

The Pi pieces (argv, bridge install, idle and receipt gating, hydration, drift
settlement) live in `demi_adapters::pi::{PiHarness, PiDriver}` behind the
neutral `demi_adapters::driver::{Harness, Driver}`; demid keeps the lease, zmx,
the writer fence and Demi's identity env.

Overrides: `DEMI_PI_COMMAND`, `DEMI_SHIM_COMMAND`, `DEMI_ZMX_COMMAND` are JSON
argv arrays; `DEMI_BRIDGE_PATH` selects an explicit hook. Empty command prefixes
are refused by launchers. No real Pi was launched during implementation.

Static contract check for the receipt fix: installed Pi 1.2.0
`docs/{rpc,rpc-commands,json}.md`, `dist/modes/rpc/rpc-mode.js` (prompt response
at preflight completion; independent `void handleInputLine` dispatch), and
`dist/core/agent-session.js` (`prompt` awaits input/auth before `_startRun`).
No installed Pi process was launched for this check.

## Evidence and remaining limits

Validation at implementation time (Linux, Rust 1.96.1, then a shared
CARGO_TARGET_DIR and CARGO_INCREMENTAL=0): fmt check, strict workspace/all-target
Clippy, the then 211 workspace tests, 9 attach tests 10/10 repeated runs, the
bridge generated-type check, the host API TypeScript check (installed TypeScript
5.9.3 / @types/node 24.12.4 / Pi 1.2.0 **types only**) and 3 Node hook tests.
The shared target was later dropped: Cargo reused another jj workspace's
compiled crate (STATUS, 2026-10-25), so each workspace now builds into its own
`target/`. Current figures are in STATUS: 270 workspace tests, of which 13 are
attach tests in `crates/demi-it/tests/attach.rs`. CI has not run.

Acceptance tests in `crates/demi-it/tests/attach.rs` run real demid, shim, and
scripted fake Pi under temp HOME, plus a Python fake zmx/interactive host. They
cover continuity/no replay, detach/re-attach, all competing writer commands,
restart while attached and exit while down, restart during release, default wait
and answerable dialogs, force cancellation, recoverable create/probe failure,
trace drift outside D and unsaved /new, extension loading, private zmx env,
persisted intent, and a late failed create fenced off from an RPC writer.

Second-review fixes add `interrupt_ends_a_default_attach_wait` and tighten
`async_prompt_preflight_must_finish_before_attach_releases_stdin` to require no
`get_state` before the prompt receipt.

Limitations: no real Pi/zmx or Mac run (owner authorization/dogfood still needed).
The M1 design audit (docs/audit-m1/2-adapters-attach.md) adds: a daemon restart
during a default wait closes stdin on a busy agent and ends its turn as `parked`;
there is no in-product
release for a stuck lease; and the writer fence and `sh` wrapper are under
review.
The attached transcript is frozen until exit/rehydration; live message-granularity
session tailing is not implemented. Images/custom Pi message forms are outside
M1 hydration. Drift fallback cannot discover an outside-D /resume without the
trace. A hung Pi shutdown retains the lease rather than killing a default-wait
turn on a timer. Profile/MCP resolution remains the daemon's existing M1 scope;
this adds no director/dispatch tools, Claude handling, or trust configuration.
