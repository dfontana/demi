# M1 attach host contract

CLI/TUI integration (ticket 12; no changes to the CLI/TUI in this workspace):

1. `hello` as usual; capability `attach.pi.zmx` advertises this implementation.
2. `attach.begin {"id":"…", "force":false}`. This **waits** for idle by default,
   including any queued prompt not yet reflected by `agent_start`. Dialogs remain
   answerable through `requests.respond` while waiting. `force:true` sends Pi's
   ordered cancel-dialogs / clear-queue / abort sequence instead. Other writer
   commands are refused throughout release, attach, and RPC return.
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

## Process and durability boundary

The registry's additive `attach_leases` table retains every interval as JSON.
Intent is committed before interrupt/EOF/zmx. A Pi `get_state` round trip is the
release barrier after preceding stdin commands: a delayed stdout idle edge alone
cannot prove that a just-sent prompt has finished. RPC stdout drains through the shim,
then the child exits and the shim releases its lifetime lock before the TUI starts.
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
  `get_messages`; there is no task replay or resume message;
- a release interrupted by daemon death parks rather than starting a TUI;
- a missing zmx session without a receipt parks without automatic RPC launch,
  unless an uncertain/live fence requires retaining the lease;
- probe errors retain the lease. A failed create is retryable with begin. If its
  late-created session now exists, begin recovers that exact lease/name.
- a daemon death during RPC return reconciles a surviving shim; otherwise it
  leaves the agent parked for an explicit send/resume.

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
Last saved session_start wins, even outside Demi's session directory; an unsaved
/new keeps the old ref. With no usable trace, fallback selects the newest saved
message-bearing file modified since attach inside that agent's session dir and
warns. Torn/malformed trace lines are ignored. Pi interprets the session tree;
Demi never edits it. The small pure adapter API
`demi_adapters::pi::hydrate_messages` normalizes `get_messages` snapshots (text,
thoughts, tools/results) through the existing codec. Hydrated message ids use the
reserved L0 namespace; normal launches start at L1. Log replay encounters the
same logged hydration responses, so attached turns survive daemon restarts.

Overrides: `DEMI_PI_COMMAND`, `DEMI_SHIM_COMMAND`, `DEMI_ZMX_COMMAND` are JSON
argv arrays; `DEMI_BRIDGE_PATH` selects an explicit hook. Empty command prefixes
are refused by launchers. No real Pi was launched during implementation.

## Evidence and remaining limits

Validation (Linux, Rust 1.96.1, required shared CARGO_TARGET_DIR,
CARGO_INCREMENTAL=0): fmt check, strict workspace/all-target Clippy, and all
**211 workspace tests** pass. All **9 attach tests pass 10/10 repeated runs**,
with no remaining fake-host processes. Bridge generated-type check, host API
TypeScript check (installed TypeScript 5.9.3 / @types/node 24.12.4 / Pi 1.2.0
**types only**) and **3 Node hook tests** pass. CI is updated but has not run.
A shared-target disk-full failure was encountered before final validation; it
was resolved without deleting any other worker's artifacts here.

Acceptance tests in `crates/demi-it/tests/attach.rs` run real demid, shim, and
scripted fake Pi under temp HOME, plus a Python fake zmx/interactive host. They
cover continuity/no replay, detach/re-attach, all competing writer commands,
restart while attached and exit while down, restart during release, default wait
and answerable dialogs, force cancellation, recoverable create/probe failure,
trace drift outside D and unsaved /new, extension loading, private zmx env,
persisted intent, and a late failed create fenced off from an RPC writer.

Limitations: no real Pi/zmx or Mac run (owner authorization/dogfood still needed).
The attached transcript is frozen until exit/rehydration; live message-granularity
session tailing is not implemented. Images/custom Pi message forms are outside
M1 hydration. Drift fallback cannot discover an outside-D /resume without the
trace. A hung Pi shutdown retains the lease rather than killing a default-wait
turn on a timer. Profile/MCP resolution remains the daemon's existing M1 scope;
this adds no director/dispatch tools, Claude handling, or trust configuration.
