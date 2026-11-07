# Demi: status

Current state only; keep it short. History, per-ticket evidence and review reports are in jj history (this file was rewritten in jj change `pplnkzzl`; `jj file show -r pplnkzzl- STATUS.md` has the long form). Milestones and backlog: [ROADMAP](docs/ROADMAP.md).

## Now (2026-11-07)

- **M1** passed the owner's Linux dogfood. **M2** (directors) is built and in daily use: the owner drives a director and its workers on Demi itself, and the director integrates worker changes into mainline on request. Formal M2 exit is the owner's call (Q45).
- **M3**: `@` completion, stale-workspace handling and agent-named workspaces are built and reviewed; hunk, kitty tab attach and workspace shell/editor are not started.
- **Installed**: `~/.cargo/bin/demi` is the Rust 1.96.1 release build of mainline `vkmsmrun / 60442ed596a1` (2026-11-07; SHA256 `1cfe3eccbd36…`). Owner config keeps `[launch.env] CARGO_TARGET_DIR = "{cache}/target"` and `[director] exclude_tools = ["subagent"]`, and now sets `name = "Demi"`. No live restart/relaunch was performed: running demid and the director still use their older binary/bridge.
- **Integrated**: narrow inbox list→detail navigation, a compact two-row identity header, a count-free waiting-mail pulse, and the review fixes below (`mzlqpmkm`).
- **Images and Mermaid diagrams** (reviewed `ozlsnulo`, integrated above `kwrnwrty`, display only, installed on disk; activation pending): confirmed kitty graphics enables Pi images and complete Mermaid blocks inline; text/ASCII fallbacks otherwise (DESIGN §12). Mermaid PNG export is always built in, with no feature flag (owner). Recovery findings are fixed; final independent adversarial and fake-terminal journey review approved the bounded change, with the probe limit below. Real-terminal visual acceptance remains.
- `agents.compact` waits up to 10 minutes for its reply (it used the 30 s default, so a 47 s director compaction reported a timeout although Pi succeeded). Methods with long replies are now listed in one table, `LONG_REPLIES` in `crates/demi/src/client.rs`.
- **Configurable director name** (`vkmsmrun`, reviewed and integrated): installed and configured as `Demi`, pending daemon restart. Renaming preserves the existing id/session/children; the older surviving bridge also needs a same-session harness relaunch for its named prompt. Workers keep their own identities; collisions refuse without renaming them. See DESIGN §11.
- **Release profile** (2026-11-07): symbol stripping, fat LTO, one codegen unit; keep opt-level 3 and unwinding. [Size evidence](docs/REFERENCE.md#release-profile-2026-11-07-linux) favors this combination; runtime performance was not compared. Installed above; activation pending.
- No CI. macOS is untested (real-Mac check deferred).

## Validation

Director-name deployment on mainline (2026-11-07, Rust 1.96.1, offline/locked, temporary HOME, debug/incremental off, one build job): fmt and workspace/all-targets clippy `-D warnings` clean; **11 focused tests passed** (5 config/registry, 3 rename/restart/collision, attach, default/`Demi` TUI journey, bridge Node runner). Reused only the recorded mainline `integrate-media-mainline/target`; release used a fresh separate target. Release build, atomic install, byte/hash comparison and `--help`/`--version` passed. The installed binary passed two isolated fake-Pi journeys with the candidate and final owner-config copy: name/spec, CLI send/show lookup and installed role-gated bridge. Only `director.name` was added to owner config; TOML and unrelated bytes/values verified. No live owner registry/session access or RPC, provider call, restart or push. Worker evidence remains **693 workspace tests passed**, Node **18/18** and independent adversarial review without blockers; its initial unchanged delivery-test error passed isolated and full reruns, not diagnosed here. No new full-workspace run during deployment.

Combined mainline media integration, 2026-11-07 (Rust 1.96.1, offline/locked, `TMPDIR=/tmp`, temporary HOME, debug/incremental off, dedicated `integrate-media-mainline/target`): fmt and workspace/all-targets clippy `-D warnings` clean; `cargo test --workspace` **686 passed, 0 failed**, including **246** adapter/render/TUI tests and **29** TUI PTYs; an additional **5** graphics tests passed with `--no-default-features` (Mermaid PNG is still built in). The bridge Node runner passed; strict tsc was last run on `mzlqpmkm` (bridge unchanged). The final independent media re-review also passed fake-terminal journeys for display/fallback, scrolling, resize, attach/editor return and late replies; no real-terminal visual check.

Release-profile check (2026-11-07, Rust 1.96.1, offline/locked, `TMPDIR=/tmp`, debug info off, incremental off, dedicated `release-profile/target`, temporary HOME): fmt, release build of `demi`, release clippy (`demi`/`demi-it`, all targets, `-D warnings`) and two release fake-harness journeys passed: CLI dispatch/send/show and the TUI editor/inbox/terminal-restore PTY smoke. The stripped pre-media mainline ELF is 21,523,384 bytes, with no `.debug_*` or `.symtab` sections; `--help`/`--version` pass. The first build hit a 20-minute tool timeout; its warm retry passed. This was focused validation, not a new full-suite run or a runtime benchmark.

- Flaky-test fixes recovered from `nyumxqsw` and integrated above the owner's docs/release-profile work (2026-11-07): fmt and clippy clean; `cargo test --workspace` **649 passed, 0 failed** in the source workspace. After the fixes, on 4 cores with 12 busy loops: `nonzero_exit_across_restart…`, `park_then_send…` and `a_busy_director…` 0/50 each; with 8 busy loops the `tui` suite at 8 threads failed in 0 of 12 runs (before: `nonzero_exit…` 5/20 isolated, `park_then_send…` 2/40 loaded, the `tui` suite failed in 7 of 13 loaded runs).
- Follow-up recovery in `demi-flaky` (2026-11-07): fmt/clippy clean; full workspace **649 passed, 0 failed** (Rust 1.96.1, offline/locked, temporary HOME). With 12 busy loops on 4 cores plus concurrent tests, rate-limit continuation, concurrent admission, refused compaction push and attached restart each passed **40/40**; hydration suite **40/40**. Reply waits fix the director seed and hydration send setup; resume now correctly reports an in-progress stop. The reported attached-restart ConnectionReset remains unexplained (0/70 focused loaded attempts here).
- Mainline integration check on `kwrnwrty` (2026-11-07, Rust 1.96.1, offline/locked, `TMPDIR=/tmp`, debug/incremental off, temporary HOME, dedicated `integrate-flaky/target`): fmt and scoped clippy (`demi-daemon`, `demi-protocol`, `demi-it`, all targets, `-D warnings`) clean; protocol **16/16**, daemon/delivery **80/80**, hydration **4/4**, TUI PTYs **21/21**. No new full-workspace run, live harness call, install or daemon restart.
- **Never share a `CARGO_TARGET_DIR` between jj workspaces.** Cargo's freshness check is package-relative and by mtime, so one checkout can run another's test binaries without rebuilding (reproduced). This is the likely cause of the protocol snapshot "flake" (byte-identical schema, fixed by a rebuild); those two tests now name it instead.

Tests use the fake Pi and a Python fake zmx under a temporary HOME, plus disposable jj repos. Live behaviour is evidenced only by the owner's runs ([DOGFOOD log](docs/DOGFOOD.md#log)) and daily use.

## Reviews

The 2026-11-05 adversarial and user-journey reviews of `vwspyuxq` and the director-integrated TUI commits (`uvnrkypl` … `qsxyqwtz`) found no P1. Their findings are fixed in `mzlqpmkm` (the thinking colour finding was set aside by the owner):

- `space` in the inbox: the leader now takes the next key in every pane, so `space x` arms the kill instead of declining the request.
- Inbox focus: Tab skips an empty inbox; entering it by Tab remembers the pane Esc returns to; answering the last open request returns there too.
- `i` puts an input left in Normal mode back in Insert, so the first typed character is no longer a Helix command.
- Footer without a leading `·`; help sized to its entries (two balanced columns, wrapping, else one scrolling column), never clipped; expanded thinking shows its body once; the inbox form row says how to answer (`ctrl+x cancel` everywhere) instead of repeating the status.
- Header model and thinking in Pi's `provider/id:level` notation, `default model` when unset.
- A failed daemon start shows only that start's `demid.log` lines.
- `[director] exclude_tools` refuses Pi `*` patterns that would match Demi's own tools (`*`, `d*`).

The PTY test regression (`tui_sends_from_editor_and_restores_the_terminal`) was fixed by the director in `yvltvsyk` (`Esc j i` after answering). The narrow inbox/mail-pulse work had its own review (director's worker); these fixes had no separate re-review.

## Owner next

1. **Activate the installed build when convenient** (not done): restart demid for the configured director name, relaunch the existing director harness on the same session for the named prompt, and reopen the TUI for the new display code. `director new` is not needed to rename the existing session.
2. **Images/Mermaid, visual check** (after activation; nothing was seen in a real terminal). In kitty: ask an agent to `read` a PNG/JPEG screenshot and expand the read row; have it answer with a ` ```mermaid ` flowchart; confirm the images, legibility on your light theme, that scrolling clips them cleanly, resizing/font-size changes re-fit them, and they come back after `space a` (attach and detach) and `ctrl+g`. Over SSH from kitty (`TERM=xterm-kitty`), the same. In Termius and inside tmux you should see only the text forms and no stray characters. With Demi itself inside zmx, note what happens (zmx answers for itself; it may show images, text, or garbage on a Termius client). Mermaid PNG export is always built in; runtime text/ASCII fallbacks remain. To avoid detection, remove kitty/Ghostty identification from `TERM`, `TERM_PROGRAM` and `KITTY_WINDOW_ID`.
3. Visual acceptance in your terminal(s) of the installed build: thinking text in gray 248, the header (`model:level`, no cache stats), the inbox list/detail flow on narrow and wide terminals, and the waiting-mail pulse.
4. [DOGFOOD try-outs](docs/DOGFOOD.md#owner-try-outs): `@` completion, stale workspaces, extension UI and alt+↑ (now that Termius uses `linux` emulation), desktop notification.
5. Decide Q45 (M2 exit) and pick the next work from the [roadmap](docs/ROADMAP.md).
6. Optional, in your Pi settings: `steeringMode: "all"` delivers every queued steer at once (Demi doesn't set it: Pi's RPC would persist it globally).

## Known limits

- **Delivery is at-least-once.** A daemon restart while Pi still holds a queued result or question can deliver it twice (the director ignores repeats by `(worker id, turn)`); Ctrl+C on the director can clear a queued result only for it to be re-pushed. Queued-push consumption matches exact prompt text, so an extension that rewrites prompts leaves it pending until the launch ends.
- **Attached Pi**: model/thinking changed inside attached Pi is reverted by the next headless launch (switch from Demi's input instead); no live transcript while attached; session switches while attached are unsupported.
- **Agent commands**: an agent's `/extension-command` to a stopped recipient whose commands this demid never discovered reaches it as a wrapped message, not a command.
- **Disk**: with `CARGO_TARGET_DIR = "{cache}/target"` every isolated Rust worker builds its own target, kept until `forget --delete-dir`; per-repo shared-mode caches are never deleted.
- **TUI**: an Esc pressed before a send's reply arrives is undone: the accepted send clears the draft and puts the input back in Insert.
- **Load-sensitive tests**: tests that send and then wait for an idle row can pass too early, since a send returns at Pi's receipt and the row stays idle until `agent_start` (widening that gap in the fake fails about ten `demi-it` tests). The reproduced `park_then_send…`, delivery director-seed and hydration-send races are fixed with reply waits; other send/idle waits remain latent (Q46).
- **Terminal probe limit**: keys typed during the 1 s startup probe are discarded. Late-reply filters are bounded (APC 5 s, partial DA1 1 s, candidate idle replay 100 ms). Owner input takes priority: if it abandons a partial DA1, a delayed suffix can still enter the editor (reproduced `i` then `22;52c`); see DESIGN §12. No lossless raw-input parsing claim.
- **Unverified live**: all image and Mermaid display (kitty, Ghostty, zmx, SSH, Termius, macOS fonts); a kitty-announcing terminal that never answers DA1 delays startup by 1 s; desktop notification backends; sleep/wake; Pi reading `@"…"` quoted paths; anything on macOS.
- The external MCP flag (`uprqvysv`) is deployed in `~/code/pi-extensions` local `master` (not pushed).
