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
  history grows while updates arrive. First-paint/streaming figures: see Measured budgets below.
- No real harness/zmx, light-terminal visual check, or macOS evidence here.
- Independent adversarial review/integration is the parent's next action;
  this recovery did not delegate or mutate shared jj history. Ticket 18's
  attach/lifecycle/queue-return work is unchanged.

## Measured budgets (ticket 24)

Measurement only; no product code changed. Linux x86_64 only, fake Pi only: no
real harness, provider, zmx or macOS numbers. Host: Intel Core i5-3570K (4 cores,
3.4 GHz, 2012-era), 15 GiB, Linux 6.19.14-200.fc43. The host was **shared and
busy** (load average 5-16 on 4 cores from other builds and agents during the runs),
so absolute numbers are pessimistic and the tails noisy. Release multicall binary
(`cargo build --offline --release -p demi-it --locked`, rustc 1.96.1), 130x36 PTY,
temporary HOME/XDG/runtime dir/`JJ_CONFIG`. The script is
[`scripts/budgets.py`](scripts/budgets.py) (`budgets.py <demi-it> paint|stream [samples]`);
it kills everything it starts.

### First paint

Clock starts just before the TUI process is forked and stops when the PTY output
contains the last transcript line (`ENDMARK`, the final markdown reply), i.e. the
first frame with the transcript shown. "Warm" = daemon already running. "Cold" =
no daemon running; the TUI auto-starts it and the agent's transcript is read back
from the retained logs (OS file cache stays warm). Small = 10 entries; large =
1000 entries (998 tool calls with 12-line code results, plus a user message and a
markdown reply with a list, link, inline code and a Rust code block). The TUI
loads the newest page (200 entries) at first paint. 12 samples per cell.

| Transcript | Start | Median ms | Min-max ms | First byte (median) |
|---|---|---:|---:|---:|
| 10 entries | warm | 126 | 124-134 | 4 ms |
| 10 entries | cold | 126 | 124-1404 | 4 ms |
| 1000 entries | warm | 126 | 124-127 | 5 ms |
| 1000 entries | cold | 179 | 126-2242 | 5 ms |

Outliers, flagged and not fixed: 1 of 12 small-cold samples took 1.4 s, and
**4 of 12 large-cold samples took 0.6-2.2 s** (627, 894, 2178, 2242 ms); an earlier
7-sample run had 2.1 s and 3.3 s large-cold samples. Warm never exceeded 153 ms in
any run. The slow cases are cold-only and mostly the large transcript, which points
at daemon startup plus replaying the retained launch log (the "reduces a launch from
its start" boundary below), compounded by host load; this was not isolated further.

### Sustained streaming

The fake Pi streams a 5000-chunk reply (`chunks`: 5000, `delay_ms`: 5; each chunk
is one 6-character token `wNNNN` plus space/newline, ~30 kB total) to a TUI focused
on that agent. The achieved rate on this host was 149-167 deltas/s (median 156), not
the nominal 200, because of the timer and host load; samples last ~32 s. CPU is user+system from
`/proc/<pid>/stat` as a percentage of one core, from sending the prompt to the last
delta event. Latency is **daemon-push to screen**: a second client subscribes and
timestamps each delta event; the PTY reader timestamps the first output bytes that
contain that token or a later one. It excludes the shim/fake-Pi hop, which the
event timestamp cannot see. 5 samples (about 25k latency points).

| Metric | Median of 5 samples | Range over samples |
|---|---:|---:|
| TUI CPU | 10.3% (PUSH idle: 0%) | 9.8-12.3% |
| Daemon CPU | 4.4% | 4.0-4.5% |
| PTY bytes written | 1.26 MB | 1.20-1.39 MB |
| Latency p50 | 53 ms | 52-66 ms |
| Latency p95 | 158 ms | 113-187 ms |
| Latency max | 1284 ms | 208-1937 ms |

Latency p50 per 1000 deltas rises from about 25 ms (first thousand) to 45-100 ms
by the third thousand and then levels off, consistent with the whole changed
message being re-rendered as it grows. **Outlier:** 4 of 5 samples had a stall of
1.3-1.9 s (1-17 deltas over 500 ms) at a random point (delta 1773-4167); not
reproduced as a periodic pattern and not attributed (host load vs the TUI render).
An earlier, partly overlapping 4-sample run saw max 379/599/422/1536 ms.

### Budgets as measured

On this host, release build, fake harness: first paint about 130 ms with a running
daemon for both 10 and 1000 entries, and a cold start of a small transcript is the
same; cold with a 1000-entry transcript has a 180 ms median but multi-second
outliers (no budget claimed for that case). Streaming at ~155 deltas/s costs about
10% of a core in the TUI and about 4-5% in the daemon, with ~50 ms median and
~160 ms p95 daemon-to-screen latency and occasional 1-2 s stalls. These are
measured values, not guarantees. Untested: macOS, real Pi output rates and a
streaming message much longer than 30 kB.

### Quiet-host re-run (after tickets 21–25)

Same host, load 1–3 (no parallel builds), same script (its `hello` now sends
protocol version 3), 12 paint samples per case and 5 stream samples.

| Transcript | Start | Median | Range |
|---|---|---:|---:|
| 10 entries | warm | 125 ms | 124–133 ms |
| 10 entries | cold | 126 ms | 125–128 ms |
| 1000 entries | warm | 126.5 ms | 125–130 ms |
| 1000 entries | cold | 126.5 ms | 125–140 ms |

Streaming, 5000 deltas at ~163/s: TUI 18.3–22.1% of one core, daemon 6.2–7.0%;
latency p50 47–55 ms, p95 125–133 ms, max 175–290 ms, none over 500 ms. Per
thousand deltas the p50 climbs 25 → 39 → 48 → 58 → 68 ms (whole-message
re-render as the message grows). No cold-start outlier or stall recurred, so the
first run's outliers are attributed to host load. CPU is higher than the loaded
run's ~10%, likely because the loaded run's sampling under contention was not
comparable; treat ~20% at ~160 deltas/s as the figure.

**M1 budget:** first paint ≤150 ms (cold or warm, up to 1000 entries); streaming
p95 ≤150 ms with no stall over 500 ms at ~160 deltas/s.
