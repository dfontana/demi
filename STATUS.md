# Demi: status

## Current (2026-10-31)

M1's owner Linux dogfood passed against Pi 1.4.0 and zmx 0.8.1; macOS remains owner-deferred (Q42), sleep/wake skipped, kitty graphics untried. No CI. See [DOGFOOD](docs/DOGFOOD.md), [M2](docs/M2.md) and [owner decisions](docs/OPEN-QUESTIONS.md).

**M2-01–13 and 15 are built, integrated and independently reviewed.** Every ticket had an adversarial and an owner-journey review against the fake harness, and a cross-feature review then walked the whole director workflow on the combined tree. Every P1/P2 those reviews reproduced is fixed with a regression, and the fixes were re-reviewed. **M2-14, the owner's live dogfood that retires `/vibe`, is the only ticket left; it is owner-only.**

History (oldest first): per-ticket changes `vpvnkqkx`…`xnpulpnk`; integrations `knxlrptl`, `mlwsuvky`, `vxssyvkr`; review fixes `kvvvlrvy`, `rslrpmxp`, `utrzzprw` (merged `xzqqytkr`); cross-feature fixes `xqsxsozv`, `yrmwxztm` (merged `vzmvtzkr`, which also carries the last re-review P3s).

What the review rounds changed (details in DESIGN):
- Native `wait` honours Pi's abort: each wait runs on its own identity-bound connection, closed on abort, so an interrupted wait claims nothing (§5).
- A result or request pushed to a busy Pi as a follow-up counts as delivered only when Pi consumes it; an interrupt, kill or stop that drops it returns it to pending, and Demi's own queued pushes never land in the owner's draft (§5).
- The `answer` tool takes plain forms (`answer`, `content`, `option_id`, `action`) and the bridge wraps them per request kind; pushed requests carry an `answer with:` hint and plain JSON bodies; error/rate-limited results carry their error text; refused pushes back off 200 ms → 2 s.
- Directors are exempt from `max_running`: never queued, never holding a worker slot (lead decision, §11). Workers a director dispatches take the profile/config workspace, not the director's shared placement.
- Profiles: Pi trust flags in `DEMI_PI_COMMAND` override saved trust; `PI_CODING_AGENT_DIR` follows Pi's `getAgentDir()` (empty = unset, `~` expanded); unquoted YAML booleans/numbers are per-file errors.
- `/model` and `/thinking` persist as the agent's launch selection (row, header, relaunch, attach); children a director dispatches afterwards inherit the switched model. A slash command typed before the command list loads waits for it; the daemon refuses control-only built-ins as prompts.
- `agents.get` hides non-descendant requests from agent callers (consistency, not access control); `demi ls` columns size to content.

## Evidence

Final tree `vzmvtzkr` (Linux, Rust 1.96.1, offline Cargo, temporary HOME/XDG/Pi dirs): `cargo fmt --check`, clippy `-D warnings`, **481 Rust tests passed, 0 failed**; bridge `node --test` 12/12; strict TypeScript against installed Pi 1.4.0 declarations passed; schema and generated TS regenerated and snapshot-checked. Review reports and reproducers live under `/home/koss/.cache/demi-recovery-53107344/` (`review-final/`, `rereview/`, `rereview2/`) and `/tmp/demi-recovery-53107344/` (per-ticket reports; may be cleaned by the OS).

No live Pi/provider/MCP/network/credentials, owner sessions or state, real desktop notifications, real zmx or macOS were used. The owner's `mcp` extension `--mcp` flag change is in `~/code/pi-extensions-demi-mcp` (`uprqvysv`), reviewed, not pushed.

## Known limits worth knowing

- Under heavy parallel load (several cargo runs at once) three timing-based tests each failed once (`a_busy_director_is_not_replaced_or_duplicated`, `park_then_send_relaunches_on_the_same_session`, a hydration test); each passed on rerun and in every quiet full run. Revisit if one fails alone.
- A model/thinking change made inside attached Pi is reverted by the next headless launch's flags; switch from Demi's input to keep it.
- Queued-push consumption is matched by exact prompt text; an extension that rewrites a queued push leaves it pending until the launch ends, then it is re-pushed (at-least-once).
- Profile body is re-read on every launch; scalar options are fixed at dispatch (or by configure).
- Desktop notification backends and everything macOS remain unverified (Q42).

## Next action

Owner: run M2-14 (live director dogfood, docs/DOGFOOD.md) and decide whether `/vibe` can be retired; answer Q43 (director exempt from `max_running`) and Q44 (children inherit a director `/model` switch) in OPEN-QUESTIONS; both are built with the recommended option. Then the deferred real-Mac check.
