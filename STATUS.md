# Demi: status

Current state only; keep it short. History, per-ticket evidence and review reports are in jj history (this file was rewritten in jj change `pplnkzzl`; `jj file show -r pplnkzzl- STATUS.md` has the long form). Milestones and backlog: [ROADMAP](docs/ROADMAP.md).

## Now (2026-11-14)

- **Cleanup:** production-refactor slices advance **54→55**; the top-level checklist remains **108/146**. The independently approved code candidate `4a83641468fe7beceff8c7f6eaf54185d62067d0` is the `cleanup-bugfix` tip. Only the nested `Completion::Models`/`App::on_models` child is complete; the broader `complete()` row and `on_controlled`, `on_interrupted`, `key_with_worker`, and `input_key` remain open. Next: owner-directed integration.

- **Opt-in ntfy phone push** (local `main` build `c642897a`, installed and restarted 2026-11-09): `[notify.ntfy] server_url/topic`, direct curl delivery, director-only questions/errors/rate limits and successful settlement after the whole registry is quiet. Transition dedupe, silent restart baseline, explicit normal priority, plain title/body/emoji tag only; README and DESIGN §12 describe limits. Review fixes require HTTP 2xx, redact parser/reload diagnostics, preserve independent live root attention across unrelated replay, retain idle dedupe across stats traffic, distinguish explicit outer-run identity from compaction/activity, retain persisted error origins, and cancel/reap curl on normal shutdown; self-hosted iOS forwarding is documented. Rust 1.96.1 offline/locked, temporary HOME, `TMPDIR=/tmp`, dedicated cache target, debug/incremental off: scoped daemon checks/clippy and **81 daemon/workspace, 56 adapter and 22 protocol tests passed** (159 total), including **25** focused config/lifecycle/replay/compaction/fake-curl/local real-curl checks. No full-workspace build or live ntfy/iOS delivery check; no remote push.

- **Transcript drag-to-copy** (integrated on local `main`, not included in the installed binary): left-drag highlights visible source cells and release copies automatically with a two-second **Copied!** toast. Logical source mapping preserves real newlines, Unicode, tabs and Markdown/table semantics without copying soft-wrap artifacts; existing arboard is retained for drag-copy, yanks and `/copy`. Independent review approved. Rust 1.96.1 offline/locked: 218 render/TUI tests plus scoped formatting and clippy passed; 40,960 Unicode/whitespace combinations and prior regressions passed across widths 1–80. No full-workspace build or real desktop/macOS clipboard test; owner terminal/clipboard acceptance remains.

- **OSC 52 copy** (local `main`, not installed): copies also go to the terminal over OSC 52, so they reach the owner's clipboard over SSH and through zmx. arboard now has Wayland (`wayland-data-control`, pure Rust, so nothing new to link) and is used as a best-effort local copy. Owner checked that OSC 52 passes through zmx over SSH to kitty; the TUI build itself has not been tried live.

- **Inter-agent mail rows** (working revision, not installed): received envelopes now share tool/thinking indentation and have no `›`; sent messages remain ordinary `send` tool rows. Focused render/TUI tests, fmt and scoped clippy pass offline on Rust 1.96.1. Next: independent review and owner visual acceptance.

- **M1** passed the owner's Linux dogfood. **M2** (directors) is built and in daily use: the owner drives a director and its workers on Demi itself, and the director integrates worker changes into mainline on request. Formal M2 exit is the owner's call (Q45).
- **M3**: `@` completion, stale-workspace handling and agent-named workspaces are built and reviewed; owner decisions Q45/Q46 and live acceptance remain (ROADMAP). Hunk, kitty tab attach and workspace shell/editor move to M6, not started.
- **Installed**: `~/.cargo/bin/demi` is the Rust 1.96.1 release build of local `main` `c642897a` (2026-11-09; SHA256 `80c9e4020ee5…`). Owner config keeps `[launch.env] CARGO_TARGET_DIR = "{cache}/target"` and `[director] exclude_tools = ["subagent"]`, sets `name = "Demi"`, and enables `[notify.ntfy]` (topic in the mode-0600 config). demid was restarted on it (2026-11-09; PID 1865494; three agents remained, one running). The director still runs as `Demi`. The director's Pi was not relaunched, so its bridge is the older one; a TUI opened before the restart still runs the old display code.
- **Integrated**: narrow inbox list→detail navigation, no narrow identity row, a count-free waiting-mail pulse, and the review fixes below (`mzlqpmkm`).
- **Images and Mermaid diagrams** (reviewed `ozlsnulo`, integrated above `kwrnwrty`, display only, installed on disk; activation pending): confirmed kitty graphics enables Pi images and complete Mermaid blocks inline; text/ASCII fallbacks otherwise (DESIGN §12). Mermaid PNG export is always built in, with no feature flag (owner). Recovery findings are fixed; final independent adversarial and fake-terminal journey review approved the bounded change, with the probe limit below. Real-terminal visual acceptance remains.
- **Director scrollback** (`ymzowntz` and follow-up `ryxozovo`, installed; demid restarted): mail — a user turn made only of pushed results, agent messages or requests — is one collapsed row like a tool (a failed result's status and `error:` line in red, a request's question). The owner found the director's background band too stark, so the follow-up drops it: one blank row parts prose from each run of tool/thinking rows, which sit two columns in without the `→`; the narrow identity header is one row, so the model shows once (DESIGN §12). `ymxlywqx` (installed; demid restarted) goes further: the owner's messages are flush-left bold cyan with no `›`; the narrow identity row is gone and the throbber and `✉` lead the footer at every width; the agent header's name is drawn as a tab; the dead tab-strip switcher code is removed. `zvotzons` (not installed) adds a blank row above and below each owner message. Next: owner reviews `zvotzons`, then install.
- `agents.compact` waits up to 10 minutes for its reply (it used the 30 s default, so a 47 s director compaction reported a timeout although Pi succeeded). Methods with long replies are now listed in one table, `LONG_REPLIES` in `crates/demi/src/client.rs`.
- **Configurable director name** (`vkmsmrun`, reviewed and integrated): installed, configured as `Demi` and active since the daemon restart. Renaming preserves the existing id/session/children; the older surviving bridge also needs a same-session harness relaunch for its named prompt. Workers keep their own identities; collisions refuse without renaming them. See DESIGN §11.
- **Release profile** (2026-11-07): symbol stripping, fat LTO, one codegen unit; keep opt-level 3 and unwinding. [Size evidence](docs/REFERENCE.md#release-profile-2026-11-07-linux) favors this combination; runtime performance was not compared. Installed above; activation pending.
- No CI. macOS is untested (real-Mac check deferred).

## Validation

App::on_models extraction, code candidate `4a83641468fe7beceff8c7f6eaf54185d62067d0`: independent review approved. Rust **1.96.1**, offline/locked:
- Picker-filtered `demi-tui` tests — **9 passed**.
- Each of these focused filters — **1 passed**: `shift_tab_cycles_to_the_next_thinking_level_without_touching_the_draft`; `typing_thinking_with_an_argument_straight_through_applies_it`; `unknown_control_leader_and_empty_thinking_cycle_report_status`.
- Exact `demi-it` TUI journey `tui_completes_slash_commands_opens_model_picker_and_retains_refused_draft` — **1 passed**.
- `cargo fmt --all -- --check` — passed.
- `cargo clippy -p demi-tui -p demi-it --all-targets --offline --locked -- -D warnings` — passed.

Linux/fake-harness evidence only; no full TUI-suite or workspace validation, live-harness, real-terminal, or macOS validation. This docs-only record reran no code tests.

Other independently reviewed checklist evidence still cited by [CLEANUP](docs/CLEANUP.md) (Rust 1.96.1, offline/locked; scoped Linux/fake-harness evidence unless noted):
- Result-envelope fixture `a3466a0bb7dbba94cd15987c761eb0c533900a0c` (test-only): Rust 1.96.1 offline/locked; 11 daemon delivery tests, bridge Node delivery/tools 16 tests (reviewer ran all 41), exact fake-client `demi-it` bridge journey 1 passed, fmt and scoped daemon/it clippy passed. No live Pi/full-workspace validation.
- Path accessors `e979ccae04c7aef0213fb36ec6311e6f0a38b29f`: reviewer passed 25 `demi`, 144 daemon unit, 7 daemon workspace tests, focused attach-restart and CLI/TUI detach–reattach journeys, fmt and scoped all-target clippy. Linux/fake only; no full-workspace, live-harness or macOS validation.
- Exit receipt reader `6452411f397dde59512f5913d664f280d8bfa818`: reviewer approved; 147 daemon lib tests, two exact fake-harness journeys, fmt and scoped daemon/it clippy passed. Tests do not directly exercise `Actor::lost` or inject registry/reply failures; those paths were reviewed for source equivalence. Linux/fake only; no full-workspace, live-harness or macOS validation.
- Director-list scans `b494e12018b051fd018b7c932945928e6e2165a1`: 145 daemon unit + 7 workspace tests and two exact fake-daemon journeys, fmt and scoped clippy passed; reviewer additionally ran 968 workspace tests. No live-harness or macOS acceptance.
- `Actor::emit` mode `0c3df6a561438f7bfdc119908c16fec22fff9047`: 150 daemon lib tests, six exact fake-daemon journeys (1 each), fmt and scoped daemon/it clippy passed; independent review approved. Linux/fake only; no full-workspace, live-harness or macOS validation.
- Pi diagnostic label `71593621e2367bd35a720b8556dcdafeab57039c`: 76 adapter tests, two focused codec/hydration tests and one exact fake-harness hydration journey, fmt and scoped adapter/it clippy passed; implementer and reviewer approved. Linux/fake only; no full-workspace, live-harness or macOS validation.

## Owner next

1. **Activate the installed build** (demid restarted 2026-11-07): relaunch the existing director harness on the same session so the named prompt uses the new bridge, then reopen the TUI for the display changes. `director new` is not needed.
2. **Images/Mermaid visual check** (after activation; not yet seen in a real terminal). In kitty, ask an agent to read a PNG/JPEG screenshot and expand the read row, then have it answer with a Mermaid flowchart. Check image visibility and light-theme legibility, clean scroll clipping, resize/font-size refitting, and recovery after `space a` attach/detach and `ctrl+g`. Repeat over SSH from kitty (`TERM=xterm-kitty`). In Termius and tmux, verify text fallbacks with no stray characters; with Demi inside zmx, note that zmx answers for itself and whether the Termius client shows images, text or garbage. Mermaid PNG export is built in; runtime text/ASCII fallbacks remain. For detection testing, remove kitty/Ghostty identifiers from `TERM`, `TERM_PROGRAM` and `KITTY_WINDOW_ID`.
3. **Other TUI visuals:** on the installed build check thinking text in gray 248, the `model:level` header (no cache stats), inbox list/detail at narrow and wide widths, and the waiting-mail pulse.
4. Run [DOGFOOD try-outs](docs/DOGFOOD.md#owner-try-outs): `@` completion, stale workspaces, extension UI, Alt+↑, notification and sleep/wake.
5. Decide Q45 (M2 exit) and Q46 (thinking status on send receipt versus idle lag); see [ROADMAP](docs/ROADMAP.md). The real-Mac check is also pending.

## Known limits

- Delivery is at-least-once; a queued result/question can be delivered twice after restart. Queued-push consumption matches exact prompt text.
- Attached Pi changes to model/thinking are reverted by the next headless launch; attached transcript updates and session switches are unsupported.
- TUI Esc before a send reply can be undone when the accepted send clears the draft and restores Insert mode.
- Some tests wait for idle rows after send receipt and remain load-sensitive (Q46).
- The attached-restart test's reported `ConnectionReset` remains unexplained; 0/70 focused loaded attempts reproduced it during the investigation.
- Terminal probe startup discards keys for 1 s; bounded late-reply filters are not lossless raw-input parsing.
- Live image/Mermaid display, macOS behavior, sleep/wake and notification backends remain unverified.
