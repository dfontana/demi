# Demi: status

Current state only; keep it short. History, per-ticket evidence and review reports are in jj history. Milestones and backlog: [ROADMAP](docs/ROADMAP.md).

## Now (2026-11-16)

- **Cleanup** (`cleanup-bugfix` bookmark, on `main`, not installed): the code-quality cleanup (its checklist is finished and retired, so its history is in jj; decisions that still apply are in DESIGN). Cleanup changes no behaviour except where the owner decided (D3, D6, D8, D11–D15, D17, D18, D23–D25, D29, F1, F3; listed in the commits). Protocol is now **5**: an installed demid and bridge must be restarted together with the new `demi`.
- **Simplification sweep** (two `simplify: pass N` commits on `cleanup-bugfix`, 2026-11-17): about 1,500 fewer hand-written lines (79.2k → 77.7k) and no behaviour change. The wire drops fields nothing read (protocol stays 5); Pi session-stats decoding now ignores bad values in the fields it no longer keeps. Validation and open owner questions are in the commit descriptions.
- **Agent names (D25):** demid resolves names and id prefixes (`agents.resolve`, added to protocol 5); the CLI and bridge no longer resolve on their own.
- **OSC 52 copy** (`main`, not installed): copies also go to the terminal over OSC 52, so they reach the owner's clipboard over SSH and through zmx; arboard (now with Wayland) is a best-effort local copy.
- **M1** passed the owner's Linux dogfood. **M2** (directors) is built and in daily use; formal exit is the owner's call (Q45). **M3**: `@` completion, stale-workspace handling and agent-named workspaces are built; Q45/Q46 and live acceptance remain. M6 items not started.
- **Installed**: `~/.cargo/bin/demi` is the Rust 1.96.1 release build of `main` `c642897a` (2026-11-09), with opt-in ntfy push configured. Owner config keeps `[launch.env] CARGO_TARGET_DIR = "{cache}/target"`, `[director] exclude_tools = ["subagent"]` and `name = "Demi"`.
- No CI. macOS is untested (real-Mac check deferred).

## Validation

Third-pass commits on `cleanup-bugfix`, Rust 1.96.1, `--locked`, its own `CARGO_TARGET_DIR` (never share one between jj workspaces: Cargo can run another checkout's test binaries), temporary HOME: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace --no-fail-fast` (which now includes the schema/TypeScript staleness checks) pass; bridge Node tests and `node bridge/typecheck/check.mjs` pass. Linux, fake harness only; no live harness or macOS run.

**Next:** owner review of the cleanup branch, then integrate it into `main`, install, and restart demid and the director's harness (protocol 5).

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
