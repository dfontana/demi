# Demi: status

Current state only; keep it short. History, per-ticket evidence and review reports are in jj history. Milestones and backlog: [ROADMAP](docs/ROADMAP.md).

**Shim simplification candidate (isolated; not installed):** demid owns headless pipes and the journal; a private guard retains writer authority through cleanup. Headless runs become interrupted across daemon restart, stable zmx attaches remain, and `demi resume --all` is explicit. See [handoff and cutover limits](docs/SHIM-SIMPLIFICATION.md). Do not roll the candidate onto a runtime with old writers. Linux fake-harness coverage includes crash and SIGTERM cleanup, explicit continuation without stdin replay, admitted prompt backpressure, workspace protection, attach/TUI, and closing the autostarting TUI's PTY mid-turn before reconnecting to the same daemon and launch. Next: owner checks real macOS and terminal/zmx behaviour, then decides whether to schedule a quiesced cutover. The installed/main status below is unchanged by this candidate.

**Managed workspace and feature handoff candidate (not installed or landed):** Dispatch pins an exact base and workspace placement; a cwd cannot grant membership or become a fallback. Project leads fold and reap their subordinate work, then publish one verified linear review round from the retained workspace. Owner-only landing is unchanged. The disposable fake-harness journey exercises board coordination, folding, cleanup, refused early publication, and owner review of the pin. See [managed handoff](docs/FEATURE-REVIEW.md) and the [disposable workflow](docs/DOGFOOD.md). Next: owner reviews the retained candidate and decides whether to integrate it; no live daemon or macOS acceptance yet. This is a Demi API boundary, not an OS sandbox.

**Slash-command TUI round 2 candidate (not installed):** the owner found round 1's reply-gated clearing still let a second Enter run `/compact` again. Round 2 clears input and closes the popup when the command is queued, without restoring the submission on failure or touching newer drafts. Next: owner reviews and tries the revised build.

**Director cleanup candidate (not landed or installed):** explicit combined removal can reap a director's own direct isolated project lead with a registered, owned workspace. Standalone forget, owner/project-lead authority, and all cleanup guards are unchanged; no registry migration. The disposable fake-harness journey reopens the registry before cleanup and covers refusal for other trees, nested agents, joiners, live/held writers, children, dormant users and path substitution. Linux/Rust 1.96.1: fmt, strict workspace Clippy, locked workspace tests (985 passed, 1 ignored) and strict TypeScript passed. Next: owner reviews the managed round; retain `slash-command-clear` and `local-footer-slash-build` for explicit post-upgrade validation.

## Now (2026-11-21)

- **Integrated on `main` (local, not pushed)**: one revision on top of the cleanup holds the director-loop stack (protocol **6**: joined deliveries to a busy parent, owner-prompt attribution, aligned and drag-resizable tree, `space d` removal) plus the overnight work: durable `demi review` / read-only `space v`, pull-only [parent boards](docs/MESSAGE-BOARD.md) / read-only `space b` with `board_read`/`board_post` in the default Pi tools, quiet send/inbox receipts and the glyph-only mail flash, `ntfy` idle scoped to the director subtree, and Resume All (`demi resume --all`, `space ctrl+r`) for interrupted and rate-limit-stopped agents only. demid names agents itself (`agents.resolve`, D25).
- **OSC 52 copy**: copies also go to the terminal over OSC 52, so they reach the owner's clipboard over SSH and through zmx; arboard (now with Wayland) is a best-effort local copy.
- **M1** passed the owner's Linux dogfood. **M2** (directors) is done (owner, 2026-11-18). **M3** tickets are built (`@` completion owner-tested). Then remote hosts, then Claude Code ([ROADMAP](docs/ROADMAP.md)).
- **Owner-verified** (reported 2026-11-18): notifications, `@` completion, and the post-cleanup build in use.
- **Installed** (2026-11-21): `~/.cargo/bin/demi` is the Rust 1.96.1 release build of that `main` revision (SHA256 `5c260b2dc225…`); demid restarted on it with the owner's registry (director `Demi` was rate-limited and idle, so it was left stopped). Previous binary in `~/.cache/demi-prev-install-20261121-125654.bin`, DB backup in `~/.cache/demi-db-backup-20261121-125654`. Owner config keeps `[launch.env] CARGO_TARGET_DIR = "{cache}/target"`, `[director] exclude_tools = ["subagent"]`, `name = "Demi"` and `[notify.ntfy]`.
- Hunk is a manual handoff; a saved window ID does not verify or restore its session. Multi-director remains roadmap-only. The [owner terminal and real-Hunk exercise](docs/DOGFOOD.md#feature-review-candidate) is still pending.
- No CI. macOS is untested (real-Mac check deferred).

## Validation

**Director threads and repository boards (two changes, not installed):** `space n` opens a named peer and `g` switches between roots; `director new` still replaces only the primary. Replies, questions, and push state stay with the relevant thread. The second change adds pull-only notes for directors that successfully dispatch into the same verified JJ store. The owner reads them with `demi repo-board`. Disposable Linux tests cover the 80-column launch/switch workflow, notification isolation over loopback, and concurrent peers posting to one verified repo board without waking each other. Next: review the candidate and check the workflow on the owner's terminal and Mac; no live Pi or ntfy endpoint was used.

**Unlanded integration-harness candidate:** [migration and coverage map](docs/INTEGRATION-TEST-MIGRATION.md). Rust PTY and exact Pi scripts on protocol 7, direct writer ownership, and the accepted TUI editor simplification; `demi-fake` is gone. After the editor rebase, 67 attach, CLI attach, hydration and TUI PTY tests, formatting, and strict Clippy for `demi-it`/`demi-tui` passed on Linux/Rust 1.96.1, offline and locked. The 957-test full-suite run was before the editor rebase (`4ff8225c`). Next: confirm real macOS and terminal/Pi/zmx behavior. Separate strict TypeScript was not run; no change to the install.

**`main`, 2026-11-21:** Rust 1.96.1, locked. Fmt and whole-workspace strict Clippy clean; `cargo test --workspace` 945 passed, 0 failed (includes schema/TS staleness checks and bridge Node tests). The strict TS check was skipped: no TypeScript toolchain on this machine. No real Pi/Hunk/ntfy, real-terminal or macOS testing.

**Unlanded protocol 7 candidate:** the Pi bridge consumes rendered, connection-scoped claims from demid and acknowledges them only on Pi's matching custom message event. The compacted bridge replaces mock tool and delivery suites with offline Pi 1.6.0 SDK journeys, a small wire-fault peer, and disposable real-daemon attach and wait tests. Locked workspace tests, strict Clippy and strict TypeScript passed. Pi and demid were tested separately; no live installation changed and no owner PTY or macOS acceptance yet.

**Editor-simplification extension:** the private Helix editor now lives in `demi-tui`; `demi-editor` is removed. `cargo fmt --all -- --check` and `cargo test --offline --locked -p demi-tui` passed (352 tests). This is focused evidence only; broader workspace/PTY validation and independent review remain with the lead.

## Owner next

- Review the protocol 7/editor-simplification candidate before deployment. The owner approved a coordinated breaking upgrade: settle and reap old agent processes and return attach leases first; there is no compatibility mode. The lead is covering broader validation and independent review for the editor change before landing.

0. **Try the new install** (reopen any TUI): board reads, Resume All, the mail flash, and the manual review/Hunk flow. Also try the director-loop batch (already in the installed stack; reopen any TUI): a busy director should get worker results joined in one turn; steer a worker from the TUI and check the director treats its reply as yours; read the tree on the phone; remove a stopped worker with `space d`.
1. **Images/Mermaid visual check** (not yet seen in a real terminal). In kitty, ask an agent to read a PNG/JPEG screenshot and expand the read row, then have it answer with a Mermaid flowchart. Check image visibility and light-theme legibility, clean scroll clipping, resize/font-size refitting, and recovery after `space a` attach/detach and `ctrl+g`. Repeat over SSH from kitty (`TERM=xterm-kitty`). In Termius and tmux, verify text fallbacks with no stray characters; with Demi inside zmx, note that zmx answers for itself and whether the Termius client shows images, text or garbage. Mermaid PNG export is built in; runtime text/ASCII fallbacks remain. For detection testing, remove kitty/Ghostty identifiers from `TERM`, `TERM_PROGRAM` and `KITTY_WINDOW_ID`.
2. **Other TUI visuals:** on the installed build check thinking text in gray 248, the `model:level` header (no cache stats), inbox list/detail at narrow and wide widths, and the waiting-mail pulse.
3. Run [DOGFOOD try-outs](docs/DOGFOOD.md#owner-try-outs): stale workspaces, extension UI, Alt+↑ and sleep/wake.
4. The real-Mac check, whenever the Mac is available.

## Known limits

- Delivery is at-least-once; a queued result/question can be delivered twice after restart. Queued-push consumption matches exact prompt text.
- Attached Pi changes to model/thinking are reverted by the next headless launch; attached transcript updates and session switches are unsupported.
- The attached-restart test's reported `ConnectionReset` remains unexplained; 0/70 focused loaded attempts reproduced it during the investigation.
- Terminal probe startup discards keys for 1 s; bounded late-reply filters are not lossless raw-input parsing.
- Live image/Mermaid display, macOS behavior and sleep/wake remain unverified.
