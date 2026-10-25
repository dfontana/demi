# Ticket 16: push validation and performance

Recovery evidence, Linux x86_64, 2026-10-25. No real Pi, provider, zmx, credentials,
network, or owner repository was used. `STATUS.md` and M1 ticket status are left
to the integrating agent.

## Correctness contract

- Subscribe registers before its reply. For each supplied cursor, replay comes
  from the covered ring or retained shim logs, then buffered/live events follow
  in cursor order without repeats. Disk replay uses the same driver, hydration
  marker ordering, expiry ticks, and synthetic exit-close cursors as live decode;
  it never executes logged stdin. Missing logs produce `resync`; bounded live
  queue overflow produces `lagged` and ends the subscription.
- Rows, row removal, inbox opens/closes and synthetic exit closes are pushed.
  Finished transcripts remain lazy; subscribe does not start historical actors.
- The TUI subscribes before initial hydration, buffers in-flight page events,
  deduplicates their cursors, and hydrates once on focus/connection or explicit
  invalidation. There are no periodic list/inbox/transcript RPCs. A newer resync
  invalidates an older in-flight page; a failed hydration reconnects rather than
  leaving the view stuck. Transport runs on worker/reader threads; idle loops
  do not redraw. Mutating operations are not automatically retried.
- Paging is implemented: scrolling above the loaded top prepends older pages,
  preserving viewport and expandable-item identity. Reconnect/focus resets to
  the newest page. Missing launch logs are named in the status line.

## Validation

All Cargo commands used `RUSTUP_TOOLCHAIN=1.96.1`, this workspace's own
`target/`, and `/tmp/demi-f16-validation` as cwd/TMPDIR. Dependency operations
used `--offline --locked`:

```sh
cd /tmp/demi-f16-validation
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME=/tmp/demi-f16-validation/runner-home
export XDG_STATE_HOME=$HOME/state XDG_DATA_HOME=$HOME/data XDG_CONFIG_HOME=$HOME/config
export DEMI_RUNTIME_DIR=/tmp/demi-f16-validation/runner-rt
export JJ_CONFIG=/tmp/demi-f16-validation/jj.toml
export RUSTUP_TOOLCHAIN=1.96.1 TMPDIR=/tmp/demi-f16-validation
export CARGO_TARGET_DIR=/home/koss/code/demi-f16/target
cargo fmt --manifest-path /home/koss/code/demi-f16/Cargo.toml --all -- --check
cargo clippy --offline --manifest-path /home/koss/code/demi-f16/Cargo.toml \
  --workspace --all-targets --locked -- -D warnings
cargo test --offline --manifest-path /home/koss/code/demi-f16/Cargo.toml \
  --workspace --locked
```

The runner HOME and JJ config were created under that temporary directory;
Cargo/rustup caches remained available through their explicit tool-home variables.
Fmt and strict Clippy pass. The final fully isolated workspace run passes **325 tests,
0 failed, 0 ignored**. The daemon integration file (13 tests) and TUI PTY file
(12 tests) also pass three consecutive runs together. Coverage includes:

- actual 10k-ring overflow in one live launch (1800 scripted tools): the evicted
  user message and all 1800 completions replay, with strictly increasing cursors;
- cross-launch replay, continued live delivery, restart replay equality, and
  missing-log resync;
- killed-harness tool/request closes: pushed live, identical cursors/events on
  disk replay, identical again after daemon restart;
- PTY push-only rows/transcript/inbox, cursor-boundary dedupe, dropped socket,
  `lagged`, `resync`, focus hydration, and exact list/transcript call counts;
- terminal restoration, pending attach/interrupt, draft retention, question bell,
  and no idle terminal output. Eleven PTYs use a Python fake socket; one runs
  the real daemon/shim/fake Pi in an isolated jj workspace.

Bridge generated types are current; its 3 tests and host-API typecheck pass.
The commands equivalent to the package's test/typecheck scripts were run from
that disposable cwd with temporary HOME/XDG/runtime/JJ_CONFIG/TMPDIR:

```sh
node /home/koss/code/demi-f16/bridge/generate.mjs --check
node --test /home/koss/code/demi-f16/bridge/test.mjs
BRIDGE_NODE_MODULES=/home/koss/code/demi/bridge/node_modules \
PI_PACKAGE=/home/koss/.local/share/mise/installs/npm-earendil-works-pi-coding-agent/1.2.0/lib/node_modules/@earendil-works/pi-coding-agent \
node /home/koss/code/demi-f16/bridge/typecheck.mjs
```

Existing installed dependencies were read only; no package or lockfile changed.

## Owner-journey walkthrough (fake only)

```sh
cd /tmp/demi-f16-validation
python3 /tmp/demi-f16-validation/journey.py
```

Passed against the built debug CLI/TUI: create an isolated disposable jj repo;
dispatch three named workers into three workspaces; open the TUI; close its
terminal with a busy worker; restart the daemon; reopen the TUI; answer the
third worker's question; send a steer from the input; inspect a non-empty
`demi diff` and the same change from the owner's checkout with `jj diff`;
park, forget (directory kept, then explicitly deleted), and remove all three.
The fake tool does not execute filesystem writes, so the workspace edit for
diff review was explicitly simulated by the probe, not claimed as harness
execution. No merge/land operation exists in Demi; review was verified, not an
automatic merge. Attach was exercised separately by the existing fake-zmx
integration suites, not by a live zmx command in this walkthrough.

What the owner hits: dispatch/park/diff/forget still need the CLI, as documented;
the TUI handles the streaming display, reopen, inbox answer and steering without
polling. No new push-specific journey trap was observed. The temporary script
and `journey.json` result are retained with the measurement handoff files.

## Bounded idle CPU measurement

Release multicall binary (the same `demi` entry point, with `fake-pi` available):

```sh
cargo build --offline --manifest-path /home/koss/code/demi-f16/Cargo.toml \
  --release -p demi-it --locked
python3 /tmp/demi-f16-validation/measure.py
```

The standalone measurement script and raw handoff logs are preserved in
`/tmp/demi-f16-validation/` (not committed product artifacts):
`measure.py`, `measure-final.jsonl`, `measure-tools-ui.jsonl`, and
`measure-tools-debug-ui.jsonl`. The script creates a fresh absolute temporary
cwd and HOME/XDG/runtime/JJ_CONFIG; clears the child environment; launches only
this binary's daemon/shim/fake Pi; and parks/removes all agents on completion.
Process checks after probes/tests found no remaining fake/daemon processes.

Method: scripted bash tool results of `"line of tool output\n" * 400`, one
short user message and reply. Verify exactly 2/200/400 reduced entries with
`transcript.get(limit=1000)`. Open a 130x36 PTY, allow 3 s startup, and for 400
entries scroll above the newest 200-entry page. A terminal screen model asserts
`Start of history` after the older page loads, so this is **400 loaded entries**,
not just a 400-entry daemon with a 200-entry TUI. Sample user+system CPU ticks
from Linux `/proc/<pid>/stat` twice for 5 s each while draining the PTY. Host:
Linux 6.19.14-200.fc43.x86_64; rustc 1.96.1; `CLK_TCK=100`. Report percentage of
one core, not machine-wide percentage. Resolution is 0.2 percentage points per
5 s sample; zero means less than one counted tick, not a mathematical zero.

| Loaded entries | Full 1000-limit JSON reply bytes | TUI CPU, two 5 s samples | Daemon CPU, two samples | Idle PTY bytes |
|---:|---:|---:|---:|---:|
| 2 | 392 | 0.0%, 0.2% | 0.0%, 0.0% | 0, 0 |
| 200 | 3,399,297 | 0.0%, 0.0% | 0.0%, 0.0% | 0, 0 |
| 400 | 6,832,697 | 0.0%, 0.0% | 0.0%, 0.0% | 0, 0 |

These samples meet the bounded idle target of <1% of one core for each process,
independent of the tested transcript lengths. They are not first-paint,
sustained-streaming, provider, or macOS measurements.

## 600 versus 1100 fake tool calls

Investigated the earlier report (600 about 3 s; 1100 over 15 s) using a scripted
turn file rather than a huge inline prompt, with small (`2` byte) and large
(`8192` byte) tool results, two samples per case. Timing starts before
`agents.spawn` and ends at `running/idle`, queried every 10 ms. A live TUI is
opened before dispatch in the UI cases, and its PTY is continuously drained.
All probes use disposable absolute cwd/state as above.

```sh
DEMI_PERF_TOOLS_ONLY=1 DEMI_PERF_WITH_TUI=1 \
  python3 /tmp/demi-f16-validation/measure.py
DEMI_PERF_BIN=/home/koss/code/demi-f16/target/debug/demi-it \
DEMI_PERF_TOOLS_ONLY=1 DEMI_PERF_WITH_TUI=1 \
  python3 /tmp/demi-f16-validation/measure.py
```

| Build / TUI | Result bytes | 600 tools (seconds) | 1100 tools (seconds) |
|---|---:|---:|---:|
| release, no TUI | 2 | 0.283, 0.263 | 0.450, 0.484 |
| release, no TUI | 8192 | 0.279, 0.296 | 0.488, 0.510 |
| release, live TUI | 2 | 0.352, 0.287 | 0.587, 0.511 |
| release, live TUI | 8192 | 0.341, 0.336 | 0.573, 0.609 |
| debug, live TUI | 2 | 1.081, 1.072 | 1.904, 1.940 |
| debug, live TUI | 8192 | 1.338, 1.358 | 2.256, 2.338 |

No nonlinear 15 s cliff reproduced. No unrelated reducer/fake-harness changes
were justified. The old run's exact script, build, payload and PTY-drain setup
were not retained, so this does not identify its historical cause. Push removes
the demonstrated periodic full-snapshot product cost; these fresh bounded
cases do not establish a universal throughput guarantee.

## Remaining boundaries / next action

- Finished-launch paging/replay still reduces a launch from its start; no
  persistent entry index/checkpoint. A slow page can delay other RPCs on the
  single host worker (never input handling or a pending attach's own job).
- Rendering of a changed streaming message is still whole-message; focused
  history grows while updates arrive. No first-paint/streaming budget is set.
- No real harness/zmx, light-terminal visual check, or macOS evidence here.
- Independent adversarial review/integration is the parent's next action;
  this recovery did not delegate or mutate shared jj history. Ticket 18's
  attach/lifecycle/queue-return work is unchanged.
