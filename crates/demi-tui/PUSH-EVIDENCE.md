# Push and performance evidence (tickets 16 and 24)

Linux x86_64 only, fake Pi only: no real harness, provider, zmx or macOS numbers. Host: Intel Core i5-3570K (4 cores, 3.4 GHz), 15 GiB, Linux 6.19.14-200.fc43, rustc 1.96.1. Every run used the release multicall test binary (`cargo build --offline --release -p demi-it --locked`), a 130x36 PTY, and a fresh temporary HOME/XDG/runtime dir/`JJ_CONFIG`; the scripts kill everything they start. The earlier runs' raw logs and validation commands are in jj history (last in jj change `rsxmxkny`).

## Push contract (ticket 16)

- Subscribe registers before its reply. For each supplied cursor, replay comes from the covered ring or the retained shim logs, then buffered/live events follow in cursor order without repeats. Disk replay uses the same driver, hydration-marker ordering, expiry ticks and synthetic exit-close cursors as live decode, and never executes logged stdin. Missing logs produce `resync`; live queue overflow produces `lagged` and ends the subscription.
- Rows, row removal, inbox opens/closes and synthetic exit closes are pushed. Finished transcripts stay lazy; subscribe starts no historical actors.
- The TUI subscribes before its initial hydration, buffers in-flight page events, deduplicates their cursors, and hydrates once per focus/connection or explicit invalidation. There are no periodic list/inbox/transcript RPCs. A newer resync invalidates an older in-flight page; a failed hydration reconnects. Transport runs on worker/reader threads; idle loops don't redraw. Mutating operations are not retried automatically.
- Scrolling above the loaded top prepends older pages, keeping the viewport and expandable-item identity. Reconnect/focus resets to the newest page. Missing launch logs are named in the status line.

Covered by the `demi-it` daemon tests (real 10k-ring overflow, cross-launch replay, restart replay equality, missing-log resync, killed-harness closes identical live and on replay) and the TUI PTY tests (push-only rows/transcript/inbox, cursor dedupe, dropped socket, `lagged`, `resync`, exact call counts, no idle terminal output).

## Idle CPU (ticket 16)

Method: scripted bash tool results of 400 lines each, one short user message and reply, verified as exactly 2/200/400 reduced entries; for 400, the TUI scrolls above the newest 200-entry page until `Start of history`, so all 400 are loaded. After 3 s of startup, user+system CPU ticks are sampled from `/proc/<pid>/stat` twice for 5 s each while draining the PTY. Percent of one core; resolution 0.2 points per sample (`CLK_TCK=100`), so 0.0% means less than one tick.

| Loaded entries | TUI CPU (two samples) | Daemon CPU | Idle PTY bytes |
|---:|---:|---:|---:|
| 2 | 0.0%, 0.2% | 0.0%, 0.0% | 0, 0 |
| 200 | 0.0%, 0.0% | 0.0%, 0.0% | 0, 0 |
| 400 | 0.0%, 0.0% | 0.0%, 0.0% | 0, 0 |

Target: <1% of one core for each process. A fake turn of 600 or 1100 tool calls settles in 0.3–0.6 s (release) and 1.1–2.3 s (debug) with a live TUI; an earlier report of a >15 s cliff at 1100 did not reproduce.

## Historical budgets (ticket 24; protocol 3)

The benchmark launcher used the retired `demi-it fake-pi` seam. The quiet-host results below were recorded at `6e03f31db408bd1d054470376c0a05a5bc8a80b3` (`rsxmxkny`), where both launcher and daemon used protocol 3. The launcher also survives in the later protocol-5 archive `daf7ede6eca0ccf9a0161534ef96fe973f059f28`; that is not the measured build. Do not run either launcher against a current binary or treat these figures as current performance evidence.

To reproduce the historical measurement in a separate jj workspace (Linux; Rust 1.96.1; no live harness or provider):

```sh
jj --config snapshot.auto-update-stale=false workspace add \
  --name tui-budget-protocol3 \
  --revision 6e03f31db408bd1d054470376c0a05a5bc8a80b3 \
  /tmp/demi-tui-budget-protocol3
cd /tmp/demi-tui-budget-protocol3
export RUSTUP_TOOLCHAIN=1.96.1
export CARGO_TARGET_DIR=/tmp/demi-tui-budget-protocol3-target
cargo build --offline --release --locked -p demi-it
python3 crates/demi-tui/scripts/budgets.py "$CARGO_TARGET_DIR/release/demi-it" paint 12
python3 crates/demi-tui/scripts/budgets.py "$CARGO_TARGET_DIR/release/demi-it" stream 5
```

The offline build requires the pinned revision's locked crate sources to already be cached; it does not install Demi or run a real harness. Use a fresh destination and target directory if repeating. The recorded figures below are the quiet-host rerun (load 1–3, after tickets 21–25). A first run on a loaded host (load 5–16) had 0.6–3.3 s cold-start and 1.3–1.9 s streaming outliers that did not recur, so they are attributed to host load. The script and results remain in history for reproducibility; this ticket does not claim current benchmark results.

**First paint.** The clock starts just before the TUI is forked and stops when the PTY output contains the last transcript line, i.e. the first frame with the transcript shown. Warm = daemon running; cold = the TUI auto-starts the daemon, which reads the retained logs (OS file cache warm). Small = 10 entries; large = 1000 (998 tool calls with 12-line code results, a user message and a markdown reply with a list, link, inline code and a Rust block). The TUI loads the newest 200 entries. 12 samples per case.

| Transcript | Start | Median | Range |
|---|---|---:|---:|
| 10 entries | warm | 125 ms | 124–133 ms |
| 10 entries | cold | 126 ms | 125–128 ms |
| 1000 entries | warm | 126.5 ms | 125–130 ms |
| 1000 entries | cold | 126.5 ms | 125–140 ms |

**Sustained streaming.** The fake Pi streams a 5000-chunk reply (one 6-character token per chunk, ~30 kB) to a TUI focused on that agent, at ~163 deltas/s achieved. CPU is user+system from `/proc/<pid>/stat` from the prompt to the last delta. Latency is daemon-push to screen: a second client timestamps each delta event, and the PTY reader timestamps the first output containing that token or a later one (the shim/fake-Pi hop is excluded). 5 samples: TUI 18.3–22.1% of one core, daemon 6.2–7.0%; latency p50 47–55 ms, p95 125–133 ms, max 175–290 ms, none over 500 ms. Per thousand deltas the p50 climbs 25 → 39 → 48 → 58 → 68 ms, because the whole changed message is re-rendered as it grows.

**M1 budget:** first paint ≤150 ms (cold or warm, up to 1000 entries); streaming p95 ≤150 ms with no stall over 500 ms at ~160 deltas/s. These are measured values on one Linux host, not guarantees. Untested: macOS, real Pi output rates, messages much longer than 30 kB.

## Limits

- Finished-launch paging still reduces a launch from its start (no persistent index), so a slow page can delay other RPCs on the TUI's single host worker (never input handling).
- A changed streaming message is re-rendered whole.
