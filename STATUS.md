# Demi: status

## Current (2026-11-01)

M1's owner Linux dogfood passed against Pi 1.4.0 and zmx 0.8.1. macOS remains owner-deferred independently of milestones (Q42); sleep/wake and kitty graphics remain unverified. No CI.

**M2-01–13 and 15 are built and integrated; the final engineering review findings are closed in `xtolsozm`. M2-14 owner run (2026-11-01, Linux, real Pi 1.4.0 director on `openai-codex/gpt-6-luna`): steps 1–7 and 9 passed, step 8 (desktop notification) skipped as unavailable, and the owner chose **not yet** to retire `/vibe`.** UX fixes from the run are in `unzkkutq` and `slqozquq` (below). The original feature reviews and later combined-tree reviews are recovered. M2-01's dedicated review was static-only; subsequent independent fake-harness journeys cover the shared Pi baseline, not a separate M2-01 journey. See [M2](docs/M2.md), [DOGFOOD](docs/DOGFOOD.md), and [owner decisions](docs/OPEN-QUESTIONS.md).

Recovered history: integrations `knxlrptl`, `mlwsuvky`, `vxssyvkr`; original review fixes merged in `xzqqytkr`; cross-feature fixes merged in `vzmvtzkr`; final corrections in `xtolsozm`. No original workspaces/revisions were discarded.

## Owner dogfood on Demi itself (2026-11-04/05) and follow-ups

The owner drove a director plus 23 workers on six small TUI requests; none landed (the director refused to integrate four times), and a Codex usage limit stopped 13 agents including the director (`stopped:rate_limited`). Read-only transcript review notes: `/home/koss/.claude/jobs/53107344/tmp/dogfood-review/`.

- **Fixed in this batch (`ompywpmm`, `ntskozmp`, `swqmkqyr`, review fixes, narrow layout `vylknukk`):** alt+↑ returns only the owner's queued messages and requeues others' in their mode; Ctrl+C labels others' texts in the draft; the queue display folds others' messages into one count line; the director integrates when the owner explicitly asks (Round 11), and its agents list shows `jj demi-<name>@ in <path>`; default limits 50 running / 50 writers per repo; narrow terminals stack the tree as a Tab-reachable pane. The owner's dogfood config was deleted (owner, 2026-11-04).
- **Observed, not a Demi bug:** the owner's Alt+↑ never reached Demi over SSH (`TERM=xterm-256color`; no `clear_queue` in the director log), so Up-arrow recall made it look like editing a steer and the original was delivered too. Pi's `steeringMode: "all"` (owner's Pi settings) delivers all queued steers at once; Demi doesn't set it because Pi's RPC persists it globally.
- **Next batch (proposed, owner to confirm):** (1) agent-origin messages arrive unattributed, so the director took workers' messages for the owner's: wrap as `<agent-message from=…>`; (2) a worker can send to, wait on and kill itself, and send/stop have no subtree check: refuse self-targets, tell workers their name/parent, restrict to parent and subtree; (3) nested dispatch deadlocks under capacity (a parent in `wait` holds a slot while its children queue; sends to queued agents are refused); (4) the director's `wait` delays the owner's queued messages: return early on an owner message; (5) limits need a daemon restart that breaks in-flight `wait`s; (6) usage/context refresh only at `agent_end`; (7) no director `remove` tool; (8) workers get no role prompt, so they follow the repo's AGENTS.md and fan out (implementer + two reviewers each, ~110 coordination sends): add a worker prompt (do the task yourself, use Pi `subagent` for helpers, message the parent only for blockers); (9) the director investigates before dispatching; (10) per-workspace `CARGO_TARGET_DIR` outside the working copy, deleted on forget (workers chose their own: ~13G under `~/.cache`, some inside workspaces where jj snapshotted them, cargo lock waits of 120–240 s).
- **Owner decisions open:** default `max_depth` (2 allowed grandchildren; the run used the Codex quota in ~50 min) or a per-account cap; whether children share the parent's workspace; whether the director's default base should be `trunk()` rather than `@` (its `base: "@"` put the owner's unlanded docs into every workspace).
- Unlanded owner-requested TUI work from the run sits in workspaces `demi-dispatch-render`, `demi-dispatch-throbber`, `demi-input-vertical`, `demi-input-fixes`.

## M3 (2026-11-04)

- **M3-01 `@` file completion: built, review fixes in.** `crates/demi-tui/src/files.rs` (token, query scoping, `ignore` walk, nucleo ranking, insertion), the popup in `app.rs`, `Editor::replace`; deps `ignore` 0.4.33 and `nucleo-matcher` 0.3.1. The independent review's P2 (a picked directory re-offered itself forever; a directory under the cwd now scopes the search to its subtree of the walk, as Pi does) and P3s (open quote, recall completing instead of resending, symlinked directories, sticky hint, double space) are fixed, each with a regression test. Evidence: fmt and clippy `-D warnings` clean; `cargo test --workspace --locked --no-fail-fast` 513 passed, 0 failed (2026-11-04). Limits in [M3.md](docs/M3.md#m3-01-file-completion). **Next:** user-journey review with the fake harness, then the owner's DOGFOOD M3 step 1.

- **M3-02 stale workspaces and M3-03 agent-named workspaces: built, review fixes in.** Workspaces are `demi-<agent name>` (collision suffix from the id; name choice and `jj workspace add` under a per-repo lock, checked against jj and Demi's rows). A workspace marked stale (when Demi's settle diffstat, `demi diff` or a nested freeze hits jj's stale error) shows `stale`; before each new turn Demi probes and runs `jj workspace update-stale` (never mid-turn; only Demi-owned workspaces with no other user). Unsaved edits jj kept in a separate commit are reported by commit id, and the agent's next prompt gets a `[Demi]` note with `jj restore --from <commit> --into @ <unsaved paths>` (only the unsaved delta, attributed via the stale operation). The independent review's P1 (same-slug concurrent dispatches shared one workspace) and P2s (note re-added landed files; concurrent updates swapped kept commits) are fixed with regression tests. An independent re-review verified those and found a remaining P2 (the lock was per workspace, not per repo: concurrent same-slug dispatches from two workspaces of one repo) plus P3s (stale jj names on rows, abandon/whole-file wording, forget hiding kept edits, note riding a steer); all fixed (lock keyed by the repo store, `keptEdits` from forget, note only on a prompt that starts a turn).
- **Merged** in `wusztyoy` (parents `nrkpsotl`, `qyknksvn`). Validation 2026-11-04 (Rust 1.96.1, offline/locked, fresh temporary HOME): fmt and clippy `-D warnings` clean; `cargo test --workspace --locked --no-fail-fast` **523 passed, 1 failed** after the re-review fixes: `a_busy_director_is_not_replaced_or_duplicated` (the known load-sensitive test) failed once and passed three isolated reruns; bridge Node tests 12 passed; strict TypeScript passed. `nonzero_exit_across_restart…` failed intermittently in the agents' runs (also on the parent revision) while they shared the env script's fixed HOME; it passed with its own HOME. Installed to `~/.cargo/bin/demi` and the owner's daemon restarted (2026-11-04); existing workspaces keep their `demi-<id>` names. Fake harness and disposable jj repos only; real Pi reading `@"…"` paths is not verified.

## Profiles removed (2026-11-03, owner decision)

- Named profiles (Pi agent files, `--profile`, the bridge `dispatch` `profile`, `profiles.list`, `SpawnSpec.profile`) are gone; dispatch passes model/thinking/tools/MCP/workspace directly. Launch fields still resolve explicit dispatch → parent's persisted selection → config → harness default (Q44); the config section is now `[defaults]` (no legacy alias: an old `[profiles.defaults]` table is silently ignored, so move its keys). Demi no longer passes `--append-system-prompt`, so Pi discovers `APPEND_SYSTEM.md` itself. Validation (Rust 1.96.1, offline/locked, target `target-noprofiles`): fmt and clippy `-D warnings` passed; `cargo test --workspace --locked --no-fail-fast` **492 passed, 0 failed, 0 ignored** (44 binaries); Node bridge tests 12 passed; strict TypeScript passed. Fake harness only; Pi's own `APPEND_SYSTEM.md` discovery under Demi launches is not live-verified. **Next:** owner moves any `[profiles.defaults]` keys in `~/.config/demi/config.toml` to `[defaults]`, reinstalls and restarts demid.

## Finished in this recovery

- Native `dispatch` accepts `base` for isolated workspaces (implies isolated; refuses shared/join combinations). Root-base errors and director guidance name the native argument as well as CLI `--base`.
- Fixed a second, independently reproduced nested-dispatch P2: children inherit isolated mode, **not the parent's dispatch-specific base**. Default nested dispatch checkpoints and includes the parent's edits; a genuinely explicit child base still skips the checkpoint.
- Confirm answers coerce yes/no in `content` as well as the simple form; invalid select answers list choices; late/unavailable requests give an already-answered/no-longer-open message without exposing unrelated request bodies.
- Delayed slash catalogs preserve edited drafts but clear stale loading hints after an agent switch and do not replace an unrelated later status.
- Reconciled contradictory review/capacity/precedence docs, recovered the M2-04/13 fix re-reviews, and made the live checklist's MCP deployment and observable fields accurate. The owner confirmed Q43/Q44 during this recovery: keep director capacity exemption and switched model/thinking inheritance; no code change was needed.

Earlier reviewed fixes remain: abortable native wait; consumption-confirmed queued result/request delivery and owner-only returned drafts; natural answer shapes; request reoffer on director replacement; error text and retry backoff; director capacity exemption; agent-directory semantics; persistent model/thinking controls and safe early slash input.

## M2-14 run and follow-ups

- Passed with the owner: single shared director across two TUIs; three parallel workers (a read-only scout, two isolated writers with `base: "main"` where `trunk()` is root), third queued at `max_running = 2` until idle park freed a slot; results pushed unprompted; a worker question routed to the director, answered by the owner from the inbox, the director's late answer refused as already answered; a `scout` + `--mcp echo` loadout (tools and MCP server as intended); `/` commands, `/model` picker, `/thinking`, Shift+Tab, busy `/compact` refusal, child inheriting the switched model/thinking; auto-park and send-to-relaunch on the same session; `demi director new` refusal while busy and replacement with children moved.
- Not run: step 8 (desktop notification / kitty title badge), owner unavailable. Desktop backends stay unverified.
- Fixed during the run (`unzkkutq`, owner feedback after step 1, then an independent review's P1/P2s): director header without cwd/workspace/diff; rows show Pi's reported model/thinking (`get_state` at launch, restore and configure; display-only); `/` popup with exact-first matching and no guessing; `/model`/`/thinking` + space opens the picker (typing an argument straight through still applies it); Shift+Tab cycles thinking (no longer reverse pane cycling); click to focus panes, never through overlays.
- Fixed after the run (`slqozquq`): workers the owner dispatched are top-level in the tree, not indented as if under the director (indent follows drawn nesting, not dispatch depth); muted text and idle borders use the dimmed theme foreground instead of ANSI dark gray, which was near-white on the owner's light theme; Up on an empty input recalls messages sent to that agent this TUI session (Down steps back; in-memory only).
- **Owner "not yet" (2026-11-01), resolved 2026-11-03 (Round 10):** `/vibe` let go; profiles removed; M2-16 extension status/widgets and M2-17 queued messages + alt+up built; `!` commands out of scope; `@` completion added to M3. Originally: the Pi-UX scoping pass in [PI-UX-GAPS](docs/PI-UX-GAPS.md), for the owner to schedule. The `/vibe` decision is open again after that.

## Validation and independent review

**Latest (2026-11-03, `szznsqnk` on the profile-removal merge `spvqtwqn`):** fmt and clippy clean; `cargo test --workspace --locked --no-fail-fast` **499 passed, 0 failed**; bridge Node tests 12 passed; strict TypeScript passed; isolated HOME, Rust 1.96.1, offline. Independent reviews: `unzkkutq` (UX, P1/P2s fixed), `qwsozuwy` M2-16/17 (no P1; P2 lost-shim staleness and step-10 wording fixed, P3 layout/origin/row-size/escape fixes). In the merged full run `a_busy_director_is_not_replaced_or_duplicated` failed once under parallel load and passed three isolated reruns (known load-sensitive). `slqozquq`'s small fixes (tree indent, colours, history) have unit tests but no separate review. Installed to `~/.cargo/bin/demi`; the owner's daemon was restarted on it.

Earlier evidence:

Evidence root: `/home/koss/.cache/demi-recovery-53107344/`.

Final source validation (`pi-final3-validate.sh`, `pi-final3-*.log` and `.exit`):

- Rust **1.96.1**, offline/locked Cargo, fresh HOME/XDG/Pi directories, short temporary runtime, target `target-merge`; exact environment in the script and `pi-final3-environment.txt`.
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: passed.
- `cargo test --workspace --locked --no-fail-fast`: **487 passed, 0 failed, 0 ignored**, across 44 test binaries, including 18 TUI PTY tests and schema/generated-TypeScript snapshots.
- `node --test --experimental-strip-types bridge/test/*.test.ts`: **12 passed**.
- Strict TypeScript against installed Pi 1.4.0 declarations: passed (absolute compiler/config in the script). Full workspace build also passed.

The first recovery full run had one PTY failure (`tui_sends_from_editor_and_restores_the_terminal`: did not exit after q). It passed three isolated reruns, the next full run, and the final full run without a test/code workaround; its root cause is not established. Earlier load-sensitive failures remain historical limits. Initial strict TS failures in the final answer patch were corrected and independently re-reviewed; do not mistake the older failed logs for the final result.

Independent final reports:
- `pi-m2-readiness.md`: recovered per-ticket evidence map, including successful original M2-04/13 fix re-reviews.
- `pi-final-review/report.md`: original final findings closed; reproduced the additional nested-base P2.
- `pi-final-journey/report.md`: actual native-tool/daemon journey (24 checks), real edited-draft PTY (21), switched-agent PTY (16), and interrupt/restart delivery probes passed with documented outcomes.
- `pi-nested-review/report.md`: nested-base P2 independently closed through 11 actual native dispatches and file/commit checks, including explicit-base and shared/join controls.
- `pi-type-review.md`: final type corrections reviewed; strict TS and direct-source checks passed.

Historical reports remain under `session/`, `review-final/`, `rereview/`, `rereview2/`. The prior 481-test baseline is evidenced by `/home/koss/.claude/jobs/53107344/tmp/validate-merge2.log`; it is not the final 487-test run.

No new live Pi/provider/MCP/network/credentials, owner sessions/state, real desktop, real zmx, or macOS tests were used. Native bridge implementations ran with a mocked Pi registrar against the real disposable daemon/shim and fake harness; this does not prove real-Pi tool hosting. Release reinstall passed (`pi-final-install.log`, Rust 1.96.1, offline/locked, isolated HOME); `/home/koss/.cargo/bin/demi` matches the built artifact's SHA-256 (`pi-installed-sha256.txt`). The default workspace is now `qmnqnpsu`, based on reviewed source `xtolsozm`; only handoff/owner-decision docs differ. An installed-release smoke also passed (`pi-release-smoke.py` / `.log`): production daemon/shim with fake Pi in isolated HOME, dispatch/transcript round-trip and installed bridge hash check; all scratch processes stopped. The owner's real daemon is deliberately not restarted.

## Known limits

- Ctrl+C can clear a queued result only for it to be re-pushed and immediately start another director turn. Delivery is at-least-once: daemon restart while Pi still holds a follow-up can duplicate the stable worker/turn or request id, not just a consumption-to-mark crash.
- Queued-push consumption uses exact prompt text. A rewriting extension leaves it pending until the launch ends, then it is re-pushed.
- Model/thinking changes inside attached Pi are not read back; the next headless launch uses Demi's persisted flags. Switch from Demi's input to keep it.
- Launch choices persist at dispatch or successful configure. Desktop backends and all macOS behavior remain unverified.
- The reviewed external MCP flag is deployed on 2026-11-01: `~/code/pi-extensions` local `master` at `uprqvysv`, the checkout Pi loads (not pushed). Pi processes started before then keep the old extension until relaunched.

## Next action

Owner: try DOGFOOD's M3 steps (`@` completion; agent-named and stale workspaces), and rerun M2-14 steps 2, 5, 6 and the new step 10 (extension UI and queue) with the new build, plus step 8 when a desktop session is available, then decide step 11 (adopt the director workflow). The dogfood setup (`~/.config/demi/config.toml`, `~/code/demi-dogfood`) is still in place until the owner says to remove it. The real-Mac check remains separate/deferred (Q42); M3-01..03 are built and reviewed with the fake harness; hunk, kitty and terminal/editor remain; no live acceptance is claimed.
