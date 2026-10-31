# Demi: status

## Current (2026-10-31)

M1's owner Linux dogfood passed against Pi 1.4.0 and zmx 0.8.1; macOS remains owner-deferred (Q42), sleep/wake skipped, kitty graphics untried. No CI. See [DOGFOOD](docs/DOGFOOD.md), [M2](docs/M2.md) and [owner decisions](docs/OPEN-QUESTIONS.md).

M2-01–13 and 15 implementations are combined in default-workspace revision `vxssyvkr` from `mlwsuvky`, `uuoxuqyo`, `rtumnvmr`, `pkwylyuk`, `xnpulpnk`. **Final integration validation is in progress.** No jj history/parent mutations were made.

Integration contracts:
- Persisted results and parent request routes retain correlated acceptance/at-least-once semantics, wait priority, subtree inbox/answer isolation and first-answer wins. Director replacement reparents children/results; outstanding requests follow the worker's reparented link in the same transaction.
- Auto-park now uses the real result AND request-route stores, including reserved/unacknowledged pending batches; registry errors fail closed. Attach leases, shim receipts, queued harness work, open requests and activity remain blockers. Directors never park; idle baselines reset after daemon restart.
- Notifications observe normalized settlement/request/error events and share actual recipient eligibility with result/request routing; a dead/stopping director or attached session without its bridge is not a listener. Focus/visibility and first-TUI desktop environment stay connection-scoped/transient. Tests inject a notifier or use fake processes, never a desktop service.
- All eight native bridge tools are embedded/allowlisted. MCP selection and dispatch-time snapshot persist unchanged across headless/relaunch/attach; absent/explicit selections mask stale daemon-startup snapshots. Owner/profile addenda and role environment remain on every launch. M2-04 normalized-origin fixes and M2-13's deterministic delayed-exit restart regression are retained.

## Evidence and limits

Current partial evidence: regenerated Rust schema/TypeScript tests pass; workspace all-target `cargo check` passes; direct Node tests and strict TypeScript pass. Initial full validation exposed integration-only stale expectations (six-tool lists, queued probe's added control reply) and one request test still creating a director through unrestricted spawn; corrected before final rerun. New real-registry guard/listener/event/replacement regressions are being verified. No final all-green claim yet.

All integration commands use Linux, Rust 1.96.1, offline Cargo, temporary HOME/XDG/Pi/runtime, debug info/incremental disabled, target `/home/koss/.cache/demi-recovery-53107344/target-integration`, TMPDIR `/home/koss/.cache/demi-recovery-53107344/tmp`. Exact environment: cache `integration3-env.sh`; logs: `integration3-*`; early recovery notes: `/tmp/demi-recovery-53107344/integration3-progress.md`. Earlier `mlwsuvky` evidence (historical, not this tree): 441 Rust/9 Node tests, fmt/clippy, schema/TS snapshots and strict TypeScript; cache `integration2-final-*`, `integration2-recovery-env.sh`.

No live Pi/provider/MCP/network/credentials, owner sessions/state, real desktop or zmx, or macOS checks were used. Pi/TypeBox declarations and absolute TypeScript compiler are read-only inputs, with no package installation. The external MCP-extension flag work is separate (`uprqvysv`); this integration does not validate a live server or OAuth.

## Reviews and next action

M2-01/02 independently reviewed; M2-03 passed after its hello-refusal P3 fix. M2-04's two reproduced P2 fixes and M2-13's restart P2 fix await independent re-review. Independent adversarial and full fake-harness owner-journey reviews for the other built tickets are running/pending in sibling branches; **not claimed passed**. Integration regressions do not replace them.

**Next:** finish full fmt/clippy/workspace tests, Node and strict absolute tsc; record failures honestly, then consume sibling independent reviews and run an independent end-to-end fake CLI/TUI review of the final combined tree. M2-14 remains owner-only; retiring `/vibe` and the real-Mac check are not claimed done.
