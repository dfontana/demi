# Demi: status

## Current (2026-11-01)

M1's owner Linux dogfood passed against Pi 1.4.0 and zmx 0.8.1. macOS remains owner-deferred independently of milestones (Q42); sleep/wake and kitty graphics remain unverified. No CI.

**M2-01–13 and 15 are built and integrated; the final engineering review findings are closed in `xtolsozm`. M2-14 is still owner-only and has not run.** The original feature reviews and later combined-tree reviews are recovered. M2-01's dedicated review was static-only; subsequent independent fake-harness journeys cover the shared Pi baseline, not a separate M2-01 journey. See [M2](docs/M2.md), [DOGFOOD](docs/DOGFOOD.md), and [owner decisions](docs/OPEN-QUESTIONS.md).

Recovered history: integrations `knxlrptl`, `mlwsuvky`, `vxssyvkr`; original review fixes merged in `xzqqytkr`; cross-feature fixes merged in `vzmvtzkr`; final corrections in `xtolsozm`. No original workspaces/revisions were discarded.

## Finished in this recovery

- Native `dispatch` accepts `base` for isolated workspaces (implies isolated; refuses shared/join combinations). Root-base errors and director guidance name the native argument as well as CLI `--base`.
- Fixed a second, independently reproduced nested-dispatch P2: children inherit isolated mode, **not the parent's dispatch-specific base**. Default nested dispatch checkpoints and includes the parent's edits; a genuinely explicit child base still skips the checkpoint.
- Confirm answers coerce yes/no in `content` as well as the simple form; invalid select answers list choices; late/unavailable requests give an already-answered/no-longer-open message without exposing unrelated request bodies.
- Delayed slash catalogs preserve edited drafts but clear stale loading hints after an agent switch and do not replace an unrelated later status.
- Reconciled contradictory review/capacity/precedence docs, recovered the M2-04/13 fix re-reviews, and made the live checklist's MCP deployment and observable fields accurate. The owner confirmed Q43/Q44 during this recovery: keep director capacity exemption and switched model/thinking inheritance; no code change was needed.

Earlier reviewed fixes remain: abortable native wait; consumption-confirmed queued result/request delivery and owner-only returned drafts; natural answer shapes; request reoffer on director replacement; error text and retry backoff; director capacity exemption; profile trust/agent-directory/YAML semantics; persistent model/thinking controls and safe early slash input.

## Validation and independent review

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
- `pi-nested-review/report.md`: nested-base P2 independently closed through 11 actual native dispatches and file/commit checks, including explicit-base and profile/shared/join controls.
- `pi-type-review.md`: final type corrections reviewed; strict TS and direct-source checks passed.

Historical reports remain under `session/`, `review-final/`, `rereview/`, `rereview2/`. The prior 481-test baseline is evidenced by `/home/koss/.claude/jobs/53107344/tmp/validate-merge2.log`; it is not the final 487-test run.

No new live Pi/provider/MCP/network/credentials, owner sessions/state, real desktop, real zmx, or macOS tests were used. Native bridge implementations ran with a mocked Pi registrar against the real disposable daemon/shim and fake harness; this does not prove real-Pi tool hosting. Release reinstall passed (`pi-final-install.log`, Rust 1.96.1, offline/locked, isolated HOME); `/home/koss/.cargo/bin/demi` matches the built artifact's SHA-256 (`pi-installed-sha256.txt`). The default workspace is now `qmnqnpsu`, based on reviewed source `xtolsozm`; only handoff/owner-decision docs differ. An installed-release smoke also passed (`pi-release-smoke.py` / `.log`): production daemon/shim with fake Pi in isolated HOME, dispatch/transcript round-trip and installed bridge hash check; all scratch processes stopped. The owner's real daemon is deliberately not restarted.

## Known limits

- Ctrl+C can clear a queued result only for it to be re-pushed and immediately start another director turn. Delivery is at-least-once: daemon restart while Pi still holds a follow-up can duplicate the stable worker/turn or request id, not just a consumption-to-mark crash.
- Queued-push consumption uses exact prompt text. A rewriting extension leaves it pending until the launch ends, then it is re-pushed.
- Model/thinking changes inside attached Pi are not read back; the next headless launch uses Demi's persisted flags. Switch from Demi's input to keep it.
- Profile bodies are re-read on launch; scalar choices persist at dispatch or successful configure. Desktop backends and all macOS behavior remain unverified.
- The reviewed external MCP flag is deployed on 2026-11-01: `~/code/pi-extensions` local `master` at `uprqvysv`, the checkout Pi loads (not pushed). Pi processes started before then keep the old extension until relaunched.

## Next action

Q43/Q44 are confirmed (OPEN-QUESTIONS, Round 9). The MCP flag is deployed and the real daemon runs the M2 build. Dogfood setup is ready (DOGFOOD "M2-14 setup in place"): owner runs M2-14 in [DOGFOOD](docs/DOGFOOD.md), then removes the temporary config. Only the owner can decide to retire `/vibe`. The real-Mac check remains separate/deferred (Q42); no M3/M4 work or live acceptance is claimed done.
