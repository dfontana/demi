# M1 recovery readiness review — 2026-10-25

## Scope and result

Recovered Claude session `53107344-1b55-47c2-8ac5-ad0f17ec3752` and its interrupted ticket 16/18 agents. Their saved work in `demi-f16` and `demi-f18` was continued, not discarded. The prior 15/17/19 integration was independently verified first: 313 Rust tests, formatting, strict Clippy, bridge 3/3 and typecheck passed.

Integrated foundation chain:

- `rvwlmuuk`: prior 15/17/19 reconciliation;
- `tqslqtos`: ticket 16, push/replay/paging;
- `oruolksy`: ticket 18, attach/lifecycle, integrated on 16;
- `kvssrtzn`: recovery evidence and documentation reconciliation.

Final independent adversarial review and built fake-harness user journey found **no remaining P1/P2 findings in the exercised 16/18 scope**. This is not M1 exit sign-off.

All new reviewers used isolated contexts with `openai-codex/gpt-6.1-sol`, thinking `xhigh`. The requested Opus model was unavailable in the authenticated registry; the Sol readiness audit is a disclosed substitute, not exact fulfillment of that model-specific request.

## Findings fixed before integration

1. **P2, pushed list snapshot race.** Initial/reconnect row and inbox snapshots could overwrite notifications received after list capture. Notifications now buffer across the list snapshot and apply afterward. Unit and fake-socket PTY interleaving regressions cover it; independent re-probes passed.
2. **P3, replacement view identity.** Replacing a hydrated page retained expansion/focus/scroll indexes belonging to unrelated entries. Replacement/reconnect resets positional state; older-page prepend preserves valid identity/viewport. Regressions and independent probes passed.
3. **P2, wrong-agent queue restoration.** An interrupt completion could put worker A's cleared instructions into worker B's draft after selection changed. Completion carries the originating agent id; per-agent drafts retain existing text and receive only their own returned queue. Late send completion is similarly agent-bound. Unit tests and a delayed genuine interrupt reply in the journey exercised switch-before-completion.
4. **P2, incompatible interrupt response.** The changed interrupt result requires protocol version 2. Ticket 16's bump covers the combined integration; version 1 peers are rejected before mutation.
5. **P3, obsolete recovery advice.** Quitting during attach wait no longer says a daemon restart parks the agent. The persisted wait continues; wording and assertions were corrected.

The integration retained both tickets' shared replay behavior, synthetic exit-close cursors, hydration markers, snapshot barrier, per-agent drafts and helper/lifecycle changes. Five textual conflicts were resolved; auto-merges were reviewed. Combined regressions cover returned queues and crash closes across push, finished-log replay and restart.

## Validation evidence

Parent independently ran, with Rust 1.96.1 and offline dependencies:

```sh
cargo fmt --all -- --check
cargo clippy --offline --workspace --all-targets --locked -- -D warnings
cargo test --offline --workspace --locked
npm --offline --prefix bridge test
PI_PACKAGE=<installed Pi 1.2.0 package> npm --offline --prefix bridge run typecheck
```

**341 Rust tests passed, 0 failed, 0 ignored; bridge 3/3 passed; generated types current; host API typecheck passed.** The first parent typecheck invocation used temporary HOME without `PI_PACKAGE` and failed to locate the installed host types. Repeating with the explicit installed package path passed; this was validation setup, not a product fix.

Integration additionally repeated 47 daemon/attach/hydration/PTY tests three times, all passing. The final adversarial reviewer independently passed 154 focused tests, including 13 TUI PTYs. No source was changed by reviewers.

Raw local evidence (temporary paths, not durable fixtures):

- parent checks: `/tmp/demi-recovery-validation-CcqJWh/`;
- integration: `demi-f18/target/integration-evidence/REPORT.md`;
- final adversarial review: `/tmp/demi-final-review.Qoo6aI/`;
- independent owner journey: `/tmp/demi-owner16-18.ZhC8tc/REVIEW.md` and its scripts/screens/RPC trace.

No real harness/provider/zmx, credentials, network, owner sessions, or Mac was used. Probes used absolute disposable cwd and isolated HOME/XDG/JJ_CONFIG/runtime. No live probe-owned processes remained.

## Independent owner journey

The built CLI/TUI, real daemon/shim/helper and fake Pi/zmx were walked through:

- three distinct isolated jj workspaces, streaming steer, terminal close/reopen and daemon restart;
- inbox answer and continuation; older-page scrolling; no idle snapshot RPCs;
- interrupt A, switch to B before its reply, confirm each draft remains separate;
- default attach wait across daemon restart, same lease retained, detach/reconnect distinguished from exit, live release refused, post-exit hydration pushed;
- crash signal plus stderr reason, no auto-resume, explicit resume context;
- nonempty diff visible from the scratch owner's checkout, manual scratch landing, forget/delete/remove cleanup, harness sessions retained.

Attached messages/compaction, zmx detach and worker filesystem edits were explicit simulations, not live harness execution. Full screen/RPC evidence is in the journey report.

Nonblocking UX rough edges: a restart can briefly show generic Broken pipe wording; an old attach-result footer can outlive externally completed hydration; the narrow tree can truncate the signal/reason while `demi ls` shows it fully. These are not hidden as a clean visual-product sign-off.

## Performance and size

[Push evidence](../../crates/demi-tui/PUSH-EVIDENCE.md) records two 5-second release samples at 2/200/400 loaded entries: TUI 0–0.2% of one core, daemon 0%, zero idle terminal bytes. The independent integrated journey also saw zero RPCs/redraw bytes/CPU ticks over three idle seconds. These are bounded Linux idle measurements, not first-paint or sustained-streaming budgets.

The earlier 1100-tool-call >15 s cliff did not reproduce. Fresh release cases with a TUI took 0.511–0.609 s for 1100 versus 0.287–0.352 s for 600. Its historical cause is unknown; no speculative performance machinery was added.

Attach coordination is simpler (lease plus the existing flock; no mkdir/PID fence or shell wrapper), but ticket 18's **code-shrink target was not met**. Its pre-integration independent review measured +21 physical lines in the narrow attach/helper/fence scope and +262 across changed production Rust excluding inline tests; later draft fixes added behavior too. Do not claim an overall line reduction.

## Remaining before M1 exit

There is no demonstrated new blocker for starting the narrow owner dogfood journey, but neither documentation nor passing fake tests waives these gaps:

- Owner-authorized Linux product run, including saved session switching, terminal close while attached, real zmx/helper signal behavior, crash-mid-dialog resume, light-terminal visuals and sleep/wake; real Mac **last**. CI exists but has never run.
- TUI stop/park/resume and Resume all remain absent despite the design/owner recovery expectations. Next bounded engineering work should close these controls and the missing framing/version checks, with tests and reviews.
- Designed RPC record cap/oversized-agent-end handling, shim/harness version checks and startup handshake are still missing. First-paint/streaming budgets remain unset.
- Attached display is frozen until return; session switching replaces Demi's view. Prior suggestions to defer live tailing or preserve old-session history were not owner decisions.
- Spawn profile/MCP/limits fields are still silently ignored. Their implementation belongs to M2; explicit rejection is a proposed small follow-up, not implemented here.
- Known limits remain: forced attach/park drops queued text; a deliberately killed helper can leave its harness alive without the lock; finished-launch queries reduce whole launches. No new speculative crash-window machinery was added.

Directors, result delivery, profiles/MCP scoping, limits/queueing, broader notifications and idle parking remain M2. No live calls or fixture recording are authorized by this report. Resolve remaining M1 acceptance/scope explicitly; do not declare the milestone complete solely because foundation tickets have landed.
