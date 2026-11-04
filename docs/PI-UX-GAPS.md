# Pi TUI features missing from Demi's TUI (scoping pass, 2026-11-01)

Context: after the M2-14 run the owner said "not yet" to retiring `/vibe` and asked what a Pi TUI user would miss in Demi's TUI, and what later milestones already cover. This is a read-only pass over Pi 1.4.0's docs (`docs/*.md` in the installed package) against Demi's design and code. It records findings for the owner to schedule; nothing here is a decision.

## Owner decisions (2026-11-03, Round 10)

#1 readline keys: not wanted. #2 extension status/widgets: built (M2-16). #3 `@` completion: M3. #4 `!` commands: out of scope. #5 queued messages and alt+up: built (M2-17). #6 profile picker: moot, profiles removed. #7 images: stays Later.

## Already fixed from the run

Up-arrow recall (per agent, in memory), readable muted text on light themes, owner-dispatched workers top-level in the tree, `/` popup, `/model` + space picker, Shift+Tab thinking, click to focus, director header, Pi-reported model/thinking (STATUS "M2-14 run and follow-ups").

## Uncovered gaps, ranked by how likely they block a daily Pi user

| # | Gap | Pi | Demi today | Suggested scope | Cost |
|---|---|---|---|---|---|
| 1 | Readline keys in the input (ctrl+w, alt+backspace, ctrl+u/k, ctrl+a/e, alt+b/f) | keybindings.md | Helix-modal input; other ctrl/alt keys ignored in Insert | Add the Insert-mode set; record in `crates/demi-editor/DIVERGENCES.md` | cheap–medium |
| 2 | Extension status lines and widgets | rpc-extension-ui.md `setStatus`/`setWidget` | Decoded by the codec (`StatusLine`/`Widget`), not rendered | Header status segment; widget lines above the input | cheap–medium |
| 3 | `@` file mention / Tab path completion | usage.md | Missing | Fuzzy file picker rooted at the agent's cwd, inserting the path | medium |
| 4 | `!` / `!!` shell commands | usage.md | Refused as attach-only | Pi RPC `bash` (`excludeFromContext` for `!!`), render as an execute row; Pi runs it, so Demi stays a dispatcher | medium |
| 5 | See queued messages; dequeue without interrupting (alt+up) | usage.md | Only Ctrl+C returns the queue to the draft | Queued strip above the input; dequeue via Pi `clear_queue` | cheap–medium |
| 6 | Dispatch / profile picker in the TUI | (Demi §10/§12 planned key `p`) | CLI and director only | Leader `p`: pick a profile, type a task, dispatch | medium |
| 7 | Image paste and display | usage.md | `[image]` placeholder | Already **Later** | medium–high |

Lower value: expand-all tools / global thinking toggle, JSONL export, a `cycle_model` key, extension `set_editor_text` prefill, jump to previous/next prompt, persisting input history across TUI restarts. Unverified: whether terminal text selection still works while Demi captures the mouse.

## Covered elsewhere or deliberately out of scope

- **Roadmap:** M3 review (conflicts, stale workspaces, git-only repos, hunk, kitty shortcuts, terminal/editor in the workspace); M4 Claude Code; M5 remote hosts; Later: ACP, transcript search, budgets, images. Unscheduled design items: TOML keymap (Default N), Demi theme file (Default O), OSC 52 copy.
- **By design** (DESIGN §12 Q6, §8, §10, Q19): the TUI "watches and lightly steers"; full interaction means attach. Pi's `/tree`, `/fork`, `/clone`, `/new`, `/resume`, `/settings`, `/login`, `/scoped-models` and similar need Pi's own screen (attach), and session switches while attached are unsupported. Demi never adopts sessions it didn't start. Extension `custom()` UI and footer/header/editor replacement are no-ops in Pi's RPC mode, so only attach can show them.
