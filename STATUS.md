# Demi: status

## Where M1 stands (2026-10-29)

M1 (Pi core, human-driven) is built: tickets 01–12 and 14–26 are done ([docs/M1.md](docs/M1.md)). It is verified only against the fake Pi harness and a Python fake zmx on Linux. What remains for M1 exit is the owner's: the Linux dogfood run, then the real-Mac check last ([docs/DOGFOOD.md](docs/DOGFOOD.md), ticket 13). Nothing has run against real Pi, real zmx or macOS. There is no CI (owner, Round 7).

Two independent audits on 2026-10-28 checked the build:
- **Requirements traceability:** every M1 ticket's acceptance criterion maps to code and a passing test; no P1. The design constraints in AGENTS.md hold (no `cfg(target_os)`, crate boundaries, Pi strings only in `demi-adapters`, every jj call with `snapshot.auto-update-stale=false`, deletion only of owned dirs). A probe confirmed agents survive closing the terminal and the reopened TUI shows them.
- **User journey:** the whole DOGFOOD Linux run (steps 1–8) and the extra checks that need no real Pi/zmx work end to end against the built CLI/TUI; no P1. Ticket 26 fixed its main rough edges (below).

## Evidence

Linux x86_64, Rust 1.96.1, isolated HOME, offline, integrated tree with ticket 26 (2026-10-29): `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings` pass; `cargo test --workspace --locked` passes **361 tests, 0 failed, 0 ignored** (no `#[ignore]` anywhere). This includes 14 PTY tests of the TUI (12 against a fake socket, 2 against the real daemon/shim/fake Pi). `cargo check` for `aarch64-` and `x86_64-apple-darwin` passes for `demi-shim`, `demi-protocol`, `demi-adapters` and `demi-fake`; the full workspace can't be cross-checked from Linux (the `tree-house` C build). Measured budgets (fake Pi, quiet host): first paint 125–140 ms, streaming p95 125–133 ms at ~160 deltas/s, idle CPU <1% ([PUSH-EVIDENCE](crates/demi-tui/PUSH-EVIDENCE.md), DESIGN §12).

## Known limits worth knowing

- **Fake-only evidence.** Real Pi 1.2.0 RPC and interactive TUI, `demi attach-exec` under real zmx, a real window-close SIGHUP, kitty keyboard handling, audible BEL, light-terminal contrast, sleep/wake and all of macOS are unverified.
- **Untested paths:** Pi's streamed `thinking_delta` mapping, peer-uid rejection, the TUI's interrupted-reason row; closing the terminal is verified by a probe, not a regression test.
- **jj landing:** stale-workspace handling is M3. Moving a bookmark onto, or squashing out of, a live agent's working-copy commit can rewrite `main` or hide the agent's later edits (DOGFOOD step 7 warns).
- **Lifecycle:** a long park blocks the TUI worker for its grace period; TUI status text uses raw lifecycle labels (`stopped:user`); `demi daemon stop` with a TUI open is restarted by the TUI.
- **Ticket 18** met its behaviour but not its size target.
- **Zellij smoke test** (owner-requested, undated): the real CLI/TUI, daemon and shim with the fake Pi in an isolated HOME, driven through Zellij pane tools; reply, typed prompt, inbox answer, `space s` park, send-to-relaunch and `q` all worked. The one oddity, `relaunch after park` arriving as `eunch after park`, is explained: the text was typed in Helix Normal mode (`r e` replaces with `e`, `l` moves, `a` appends), not input loss (reproduced by the traceability audit's editor probe: `Editor::new("")`, Esc, then typing the text gives `eunch after park`).

- **Ticket 26 limits (documented, not fixed):** the TUI draws a failed agent with the idle glyph and truncates its reason in the tree; `demi ls`' CWD column shows a workspace path that was never created; a failed workspace whose directory exists (demid crashed during `jj workspace add`) still gets the forget advice and `remove --forget-workspace` refuses; a demid restart after stdin closed can let an attach cancel succeed while the harness exits (the agent ends `exited` or `interrupted`); in the TUI, `q` during a `space a` wait leaves it pending and Ctrl+C interrupts the selected agent (cancel with `demi attach --release`); an attach cancel is keyed by agent, so it could in principle cancel another client's wait on the same agent; the waiting line can print a few ms before a racing second attach is refused; the "no lease yet, retry" cancel branch is untested.
- **Journey-audit nits not in ticket 26:** the CLI detach message says "Detach with Ctrl-\" after you detached and names the ULID; `demi show` reports the current retention setting, not the one that pruned a log; a daemon config error hides the file path; a successful `demi answer` prints nothing; `demi send` doesn't say steer or queue; some errors name agents by ULID; multi-line user messages lose the hanging indent; inbox key wording varies (`x`, `ctrl+x`, cancel/decline).

## Known open risks

Carried over from the M1 design audit and earlier reviews; each was re-checked against the code on 2026-10-29. Known limits, not tickets.
- The shim drops a stdout record silently if its log append fails (`demi-shim/src/server.rs`, `let _ = s2.append(…)`), e.g. on a full disk.
- Registry write failures (e.g. `set_status`) are only logged to `demid.log`; the in-memory state and the registry can then disagree.
- A demid crash after `jj workspace add` leaves the directory behind with the workspace `failed` and not owned, so Demi won't delete it.
- An agent can run `demi dispatch` itself (it inherits `DEMI_SOCKET`): depth is recorded but no depth or concurrency limit is enforced in M1.
- Rendering: expanding a tool while the transcript follows the tail can scroll that tool's header off screen; Pi edit diffs number lines from the edit snippet, not the file; a tool's summary counts only its first edit.
- Fixes 06c #4 (commands wait for replay), #6 (persisted stop intent), #7 (a refused answer is un-answered) and #8 (startup edge cases) have no dedicated regression tests.
- `tui::pending_send_keeps_new_draft_and_never_duplicates` and `daemon::subscribe_replays_a_live_launch_after_the_ring_really_overflows` each failed once under heavy parallel load (2026-10-25) and did not recur.

## Next action

The owner runs [DOGFOOD.md](docs/DOGFOOD.md) on Linux, then the real-Mac check last. Live harness calls are owner-only.

## History

Earlier session logs and per-ticket evidence are in jj history; the last revision that contains them is jj change `snsrotqw` (commit `492b0143`), which also still holds the M1 design-audit reports and the M0 spike code (unchanged since `rsxmxkny` / `6e03f31d`).
