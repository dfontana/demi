# Integration harness migration

The original migration used protocol-6 baseline `6721088aaec697e47e395e6521906cd527cf1029`. The combined candidate builds on the accepted editor simplification at `3edcd260dc7a1239aabcf208bfac64ca6bef14ca`, above direct harness ownership at `95b230880eb8521227e1fbbd5bc695db9817c9a9` (protocol 7). Current behavior includes rendered bridge claims, generation-fenced demid-owned headless launches, and explicit resume after an interruption. A live terminal attach is separately leased and can survive demid restart.

## Historical protocol-6 measurements

The TUI suite and TUI attach journey share a Rust PTY driver and `vt100`; all 33 original `tests/tui.rs` scenarios remain. Pi-facing tests use only the strict RPC peer; the semantic simulator, old multicall subcommand, and standalone simulator tests have been removed. The protocol-specific timing launcher is archived in jj rather than presented as a current benchmark.

| Measurement | Pinned baseline | PTY pilot (`d672e53e`) | Full replacement (`5a075649`) |
|---|---:|---:|---:|
| `demi-it` tracked lines / Cargo tests | 13,701 / 215 | 14,580 / 215 | 17,220 / 212 |
| `tui.rs` plus shared PTY/daemon-peer driver lines / TUI tests | 1,872 / 33 | 2,589 / 33 | 2,669 / 33 |
| `demi-fake` tracked lines / Cargo tests | 1,766 / 16 | 1,982 / 20 | 450 / 6 |
| Other workspace Cargo tests | 718 | 718 | 718 |
| Workspace Cargo test total | 949 | 953 | 936 |

Integration consolidation accounts for the change from 215 to 212. Attach (20 → 17): one launch/resume/attach MCP matrix covers stale inherit; one real-daemon wait case covers answering and force cancellation; one gated receipt case covers the immediate and async prompt preflight before closing RPC stdin. Separate cases still test interrupting the default wait, late zmx creation, fail-closed session switch, and unacknowledged attached claims across disconnect and restart. Daemon (96 → 95): the capacity/director replacement case also checks the old director's queued child stays queued under the new director. Workspace API (21 → 22): adds separate two-workspace attribution on forget in addition to stale refresh, recovery advice and the advertised restore.

No executable caller or fixture refers to the retired `fake-pi` subcommand, `DEMI_FAKE_*`, or `fake:`/`fake-env:` prompt directives. The remaining Python `pty.fork` fixtures test interactive CLI attach-exec signals and a standalone TUI terminal plan, not the removed integration screen driver. The combined replacement removes `demi-fake` entirely. Its strict peer and the six migrated conformance tests now live in `crates/demi-it/src/scripted_pi.rs`, with a seventh test for pipe closure during read-only probes. There is no standalone fake executable or reusable simulator crate.

## Terminal assertions to carry forward

At baseline, `crates/demi-it/tests/tui.rs` had 1,872 lines and 33 tests. The Rust replacement keeps all 33 tests, using one `portable-pty` driver and `vt100` screen. Wait on rendered cells, daemon calls, or explicit gates; check raw bytes only for terminal protocol (bell, title, keyboard mode, kitty graphics, restore). Don't snapshot whole screens. A narrow no-output observation window is valid when **absence of redraw** is the assertion, not as a synchronization step.

| Baseline cases | Proof to keep |
|---|---|
| `hung`, `pending`, `spinner`, `snapshot-race`, `push` | Exit on hung hello; prevent duplicate sends and retain newly edited drafts; animate while pending or focused agent is active, stop on confirmation/error without idle redraw; preserve pushes across a stale snapshot; reconnect with cursor, deduplicate boundary replay, recover from lag/resync, don't poll. These need a controllable Unix daemon peer, not a simulated Pi. |
| `paste`, `backspace`, `gw` | Bracketed paste is literal, submits only on Enter, LF normalization; legacy DEL/BS and CSI-u press/repeat/release across external-editor suspension, exact sent text and inbox input; freshly typed word motion/change; keyboard stack, terminal flags and screen restore. |
| `bell`, `kitty`, `inbox`, `cancel`, `inbox-help`, `help-mouse` | One bell per unseen question (not on focused agent), title count and clear; draft is scoped to the removed request, repaint after editor; answer/cancel vs interrupt target; pending editor command takes `?` first; modal help cannot change mouse/interrupt target. |
| `narrow`, `narrow-tree` | Nesting/folding, one-pane navigation, wrapped request and permission text, keyboard/mouse focus, cancellable kill, scrollable help/slash completion; align status/cost/question columns and show selected truncated name. |
| `attach`, `attach-quit` | Pending handoff doesn't block pushes; Ctrl-C interrupts the selected agent's wait; foreground command and `attach.end` use same lease; quitting during release reports retained lease, not parked/resume advice. |
| Eight kitty graphics cases | Probe positive/DA1-only/silent, image and diagram upload or text fallback, exact editor input after late/split/abandoned responses. No query on ordinary terminals. |
| Real daemon: send/restore, global director, slash/model and deferred catalog, park/kill/resumes, board, remove | Editor send and inbox answer reach chosen agent; terminal restores and workspace untouched; automatic director selection, replacement and preserved history/children; model control and rejected draft, catalogue gate with no slash prompt; lifecycle/confirmation/resume-all and no task replay; board read-only at both widths; running remove refused, stopped keep/forget/delete choices affect jj tree and cache. Use actual CLI/TUI/daemon for these. |

Use the original named tests to locate exact assertions. Group cases only if all consequential outcomes remain independently observable.

## Scripted RPC consumer map

Baseline: `crates/demi-fake/src/lib.rs` 940 lines and `tests/fake_pi.rs` 798 lines / 16 tests. `demi-it` starts at 215 tests including 33 TUI tests. The multicall binary keeps the test launch seam but no longer provides the old subcommand. The removed standalone tests checked the simulator's model catalog/windows, scripted cursor, tool IDs, lazy session creation, queue/abort scheduling, compaction, dialog timeout and EOF rules. They were not checks against Pi. Demi's wire assumptions remain in `demi-adapters/tests/{pi_codec,pi_fixtures,settlement}.rs` and `fixtures/pi/`; the integration suites exercise Demi's response to explicit wire exchanges. The runner's own tests check exact matching and EOF, correlation, output order, disconnect, and gate failure.

| Consumers | What to replace; proof to keep |
|---|---|
| `tests/common/mod.rs`, `tests/test_support.rs`, `tests/daemon.rs` (its own World), `src/bin/demi-it.rs` | Supply explicit literal startup observations and scenario exchanges at the test seam. Keep isolated env, executable argv, startup failure, disposable runtime and cleanup. No fallback policy for unexpected model commands. |
| `tests/cli.rs`, `daemon.rs`, `capacity/mod.rs`, `integration/`, `history.rs`, `workspace_api.rs` | Replace implicit replies and fake prompt keywords with named wire exchanges. Keep receipts/origins/queue/clear, real CLI rendering, controls and failure diagnostics, park/relaunch/restart and cursor/dedup/history, explicit retry/resume, FIFO/capacity/director exemption, jj and lifecycle assertions. Move fake file writes into test setup, at the exact checkpoint needed by Demi's test. |
| `tests/delivery/mod.rs`, `boards.rs`, `push/mod.rs`, `desktop/mod.rs` | Script busy/idle/queued/failed states and dialogs explicitly. Gate exact acceptance/disconnect/settlement at the test-owned causal checkpoint. Keep at-least-once crash boundary and batch delivery, owner attribution, questions/routing, board isolation, notification debounce/idle/restart/error. |
| `tests/attach.rs`, `cli_attach.rs`, `hydration.rs`, `integration/mod.rs`, `delivery/mod.rs` wrappers | Remove Python proxies around the old fake when scripted output can express the same gate. Keep independent zmx/PTY concerns where still needed. Use explicit session/branch data and recorded `get_messages` / entry shapes instead of invented Pi persistence. Preserve single-writer fencing, attach waits, lease restitution, restart/history/hydration, and no inadvertent task replay. |
| `tests/tui.rs` | For real-daemon cases use the same script interface. TUI + Unix daemon-peer tests are not Pi simulations and can directly release pending RPCs. |
| `tests/bridge.rs`, `client_timeouts.rs`, `cli_typed.rs`, `mcp/mod.rs` | Distinguish the independent Node bridge tests and typed/timeout daemon peers from Pi; the local MCP catalogue exercises parsed config, not real Pi network connections. No protocol redesign here. |
| `crates/demi-tui/scripts/budgets.py`, `PUSH-EVIDENCE.md` | Retire the legacy benchmark from the active checkout and retain its historical figures and source checkout instructions at the measured protocol-3 revision. The functional coverage (push/cursor replay and no idle TUI redraw) is in the current integration suite; the historical timing measurements are not current evidence. |

`demi-it scripted-pi` accepts RPC launches only. Tests select a file via a launch's `DEMI_TEST_SCRIPT`, or use the test directory's `worker.json` or `director.json`. Reusable read-only probes have literal replies; all other requests must be declared. On shutdown, a closed stdout may prevent an optional probe reply, but cannot excuse missing ordered RPCs or failed scenario output. Use exact ordered `steps` for sequences that must run to completion, or `cases` for independent one-shot sequences selected by their exact first request. Case consumption is per process, **not** across launches. For non-replay proofs, scope declarations per launch and assert the receipt or transcript across relaunch; never infer non-replay from case consumption. Tests may append declarations atomically and gate output on a local Unix socket to order it after an observable Demi checkpoint. Neither the runner nor `World::ok` invents replies for prompts, advances a model, or writes Pi sessions. Unexpected RPC fails the peer and leaves a test-local diagnostic; a graceful `stop` plus a launch-scoped clean exit receipt also checks mandatory ordered steps at EOF. Abrupt demid death is tested via the exact peer PID recorded against `writer.may-start` and the persisted lifecycle; an abrupt death need not produce a clean exit receipt.

Wire fixtures: `pi-rpc-queue-abort` for disposition/queues/abort; `pi-ext-ui-*` for native dialogs, IDs and stdin close; `pi-after-attach-get-messages` for history. Use exact selected records or scrubbed literal reduced records, not capture wall-clock timings. Pi's model windows, default echo, scheduling, lazy file writes, switch/cancel/compaction semantics and retry policy are not Demi test contracts.

## Ordering with adjacent projects

- Shared paths likely include `Cargo.lock`, the integration multicall binary, attach/delivery/restart and startup fixtures. Integrate test dependencies with the current lock, not whole-lock replacement after another change.
- The earlier protocol-6 evidence does not certify the combined candidate. Port lifecycle outcomes instead of retaining old shim survival assumptions: the guard tears down headless peers on restart, dead dialogs expire, admitted durable intents drain, and interrupted work stays dormant until explicitly resumed. Keep rendered protocol-7 claim kinds independently acknowledgeable.
- Test on Linux with isolated Cargo targets and disposable services/home. A scripted peer is not evidence of real Pi behavior, and Linux PTY evidence is not a real macOS terminal check.
