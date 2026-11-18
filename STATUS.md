# Demi: status

Current state only; keep it short. History, per-ticket evidence and review reports are in jj history. Milestones and backlog: [ROADMAP](docs/ROADMAP.md).

## Now (2026-11-17)

- **Cleanup integrated** into `main` and installed: the code-quality cleanup, two simplification passes and the unit→integration test sweep (about 79k → 74k hand-written lines; its checklists are retired, so its history is in jj, and decisions that still apply are in DESIGN). Behaviour changes only where the owner decided (listed in the commit). Protocol is **5**; demid names agents itself (`agents.resolve`, D25).
- **OSC 52 copy**: copies also go to the terminal over OSC 52, so they reach the owner's clipboard over SSH and through zmx; arboard (now with Wayland) is a best-effort local copy.
- **M1** passed the owner's Linux dogfood. **M2** (directors) is built and in daily use; formal exit is the owner's call (Q45). **M3**: `@` completion, stale-workspace handling and agent-named workspaces are built; Q45/Q46 and live acceptance remain. M6 items not started.
- **Installed** (2026-11-17): `~/.cargo/bin/demi` is the Rust 1.96.1 release build of this `main` (SHA256 `dad45d874ffd…`); demid was restarted on it with the owner's registry (backup in `~/.cache/demi-db-backup-*`). The director `Demi` was already interrupted and was not resumed, so its next launch picks up the protocol-5 bridge. Owner config keeps `[launch.env] CARGO_TARGET_DIR = "{cache}/target"`, `[director] exclude_tools = ["subagent"]`, `name = "Demi"` and `[notify.ntfy]`.
- No CI. macOS is untested (real-Mac check deferred).

## Validation

Integrated tip (2026-11-17), Rust 1.96.1, `--locked`, its own `CARGO_TARGET_DIR` (never share one between jj workspaces: Cargo can run another checkout's test binaries), temporary HOME: fmt and workspace/all-targets clippy `-D warnings` clean; `cargo test --workspace` **866 passed, 0 failed**; codegen staleness checks and bridge Node tests (35/35) pass. The release build passed a sandboxed CLI and TUI drive (fake Pi, real zmx and jj: dispatch, isolated workspace, inbox confirm/select, steer, compact, interrupt, park/resume, daemon restart, kill/forget/remove, narrow/wide TUI, help, leader, slash popup, OSC 52 drag-copy through tmux) with no errors, and opened against the owner's real registry. Linux only; no live harness or macOS run.

## Owner next

1. **Activate the installed build** (demid restarted 2026-11-17): `demi resume Demi` (or `R` in the TUI) relaunches the interrupted director on the same session with the protocol-5 bridge; reopen any TUI started before the restart. Check drag-to-copy reaches your clipboard over SSH/zmx.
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
