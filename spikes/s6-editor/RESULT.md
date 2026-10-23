# S6 result: `demi-editor` on `helix-core`

**Verdict: Option A works. Recommendation: A, as a hybrid.** Take `helix-core` (git tag `25.07.1`) for the buffer, selection, transaction, undo and motion primitives. Keep the keymap, the mode machine and the Pi-spec semantics in `demi-editor`'s own code. That command layer has to be written either way, because `helix-term`, which holds Helix's real command set, can't be used as a library. Every case from the owner's tests passes. Six behaviours differ between the Pi spec and real Helix, and the owner should pick a side for each (see "Divergences").

Run: `cargo test` gives 58 passed, 5 ignored. `cargo test -- --ignored` runs the Pi-spec expectations that this build doesn't follow. `cargo run --example demo` is the interactive box: enter sends, alt+enter sends as follow-up, ctrl+g opens `$EDITOR`, Escape in Normal quits. A PTY smoke run of the release demo (type, send, Escape, `v l y`, quit) exits 0 and shows the NORMAL, SELECT and INSERT labels.

## Case table (src/tests.rs, driven by key sequences)

Each case gives the input text, the keys (Pi `moveToCol(n)` becomes `<esc>0` followed by `l`×n), and the expected text, cursor `(line, col)`, mode and selection. Where the owner's tests check `render(width)`, the case also checks the body rendered at width 32.

| Group | Cases | A (helix-core) | Notes |
|---|---|---|---|
| T: owner tests, ported 1:1 | 17 | **17/17** | Wrap reflow on repeated `d` (×4 tests), `d`/`c`/`v…d` inclusive, `r`, `d` at line end joins lines, `0`/`$`/`gg`/`ge`, `w`/`e`/`b`, `gw` labels (`aae abg aces`, one-character words skipped), and emoji / combining / CJK grapheme delete |
| R: README behaviours without a Pi test | 33 | **33/33** | Insert start, every Escape layer (insert→normal, select→normal, prompt, labels, normal→host), `i`/`a` with and without a selection, `o`/`O`, `x` and `xx`, `xd`, `y`→clipboard outcome, `>` and `<` on a line and on a selection, `*` with `\b` bounds, `n`/`N` wrapping, `s` regex, `/`, the `SELECT (n)` label, `v w` extend, `j`/`k`, enter / alt+enter / shift+enter, ctrl+g |
| H: Helix extras | 8 | **8/8** | `u`/`U` undo (a whole insert session is one step), `C` multi-cursor plus insert, `s` multi-select followed by `c`, `miw`, `%d`, `,`, `r` over a selection |
| D: Pi spec where A follows Helix | 5 | 0/5 (ignored) | Listed below |

The owner's `tool-focus` tests (`,` / `.` / Enter on tool rows) aren't editor behaviour. They belong to the TUI's transcript focus (§12) and aren't ported.

**Option B (port the TS to Rust over a `String`, no helix-core): estimate only, not built.** It would be about 1,000–1,100 lines. Roughly 450 of those are the command layer, labels, wrap and widget, which are shared with A. The rest replaces what helix-core supplies: grapheme stepping, word classes, vertical motion with a remembered column, an undo stack, and multi-range edit mapping. B would pass the T and R cases and match D01–D06 for free. It would have no multi-cursor, textobjects or undo unless those are written. Undo alone is about 150 lines, because Pi's editor provided it.

## What came "for free" from helix-core

- **Free:** grapheme-correct stepping and deletion (T15–T17 needed no extra code); the `w`/`b`/`e` word classes; `move_vertically`; `Selection::put_cursor`, whose 1-width semantics give Pi's inclusive `v` selections directly; `Transaction` + `Selection::map`, so typing, `d`, `c`, `r` and `>` work on N cursors with no extra code; `History`, with insert-session grouping by composing transactions; `select_on_matches` (`s` gives multi-cursor); and `textobject_word` (`miw`/`maw`, and the word under the cursor for `*`).
- **Not free:** the keymap and dispatch, `x`, `>`/`<`, `C`, `o`/`O`, `n`/`N`, `gw` labels, soft wrap (Pi's `wordWrapLine` was ported, about 50 lines), rendering, and the prompt. In Helix these live in `helix-term`/`helix-view`, which pull in tokio, LSP and the rest of the editor.

LOC written: `lib.rs` 721 (641 non-blank), `layout.rs` 96, `widget.rs` 94, `tests.rs` 454, examples 58. The owner's TS was about 1,880 lines, on top of Pi's base editor.

## Divergences: Pi spec vs Helix (the owner decides)

| # | Keys | Pi helix-mode | Helix / this build |
|---|---|---|---|
| D01 | `r B` | cursor moves right by one (col 7), an artifact of delete+insert | cursor stays on the replaced char (col 6) |
| D02 | `w` on `foo, bar` | skips punctuation → `bar` | punctuation is its own word → `,` |
| D03 | `w` at `foo⏎bar` | goes to the next line's word | stops at the newline |
| D05 | `v y` | no-op (zero-width selection) | yanks one char |
| D06 | `* N` | re-selects the same match (it searches back from the cursor, which sits at the match end) | previous match |
| — | `s` | selects the first match only | selects every match, primary first (R22 checks the primary) |

The build keeps the Pi model where the tests depend on it. In Normal mode, motions move the cursor rather than selecting the way Helix's `w` does. `$`/`ge` land on the newline / EOF. `d` deletes the char under the cursor. `/` inserts `/` so slash commands still work. My recommendation is to take Helix's side on D01–D06, since the box is meant to be Helix-like. True Helix select-on-move in Normal mode would be a one-line policy change in `motion()`.

## Costs and risks

- **Dependencies:** helix-core brings about 150 crates, 192 including build dependencies. They include `tree-house` (tree-sitter bindings). Its C runtime is compiled by `cc` (about 1.7 s), but **no grammars**: those are only fetched and built at runtime by `helix-loader`, which we never call. There is **no feature to drop tree-house**; helix-core's only features are `unicode-lines` and `integration`. It also brings `url` (with ICU via idna), `nucleo`, `chrono`, `encoding_rs`, `imara-diff`, `toml`, two regex engines, and `helix-loader`, whose build.rs runs `git rev-parse`. helix-core pins `unicode-width =0.1.12` while ratatui 0.29 uses 0.2, so both versions get built. `demi-editor` must use 0.2 for layout, as this spike does.
- **Compile time** (4 cores, cold): helix-core alone takes 62 s in debug and 129 s in release. The whole spike lib takes 54.6 s in debug, against 14.3 s for ratatui alone, so **helix-core adds about 40 s to a cold debug build**. Incremental builds are unaffected.
- **Binary size** (release, stripped): the demo is 3.55 MB against a 0.63 MB ratatui-only baseline, so helix-core adds **about 2.9 MB**. That is mostly regex-automata, regex-syntax, aho-corasick and regex-cursor (about 0.8 MB), ropey and Unicode tables. No `ts_*` symbols are linked. Demi probably links regex anyway, so the real increase would be smaller.
- **MPL-2.0:** the copyleft is per file. Unmodified use as a dependency puts no obligations on Demi's own files. Any helix file we modify or vendor stays MPL, keeps its header, and has to remain available in source form if we distribute it. That's fine for a personal tool; noted anyway.
- **Git-dep API risk: medium.** helix-core isn't on crates.io; the name is a 2021 placeholder (`0.0.0`). Releases come about twice a year (24.07, 25.01, 25.07, 25.07.1), and there hasn't been a release in over a year. The API is internal and unversioned. The 25.07 tree-sitter→tree-house rewrite changed `syntax`/`textobject` signatures. The APIs we use (`movement`, `Selection`, `Transaction`, `History`, `graphemes`) have been stable for years. Pin the tag, commit `Cargo.lock`, and wrap every helix type behind `demi-editor`'s API. The fallback is to vendor movement, selection, transaction, history, graphemes, chars and the word textobject, with MPL headers kept, trimming tree-house, ICU and nucleo. That is roughly 3,000 lines to trim, and it would recover most of the 40 s and 2.9 MB.
- **crates.io/GitHub survey (Oct 2026):** I found no Helix-style ratatui editing widget. Nearest are `edtui` 0.11 (Vim-inspired, ratatui), `tui-textarea` / `ratatui-textarea` (Emacs-style, with a Vim example), `hjkl-*` 0.43 (a Vim FSM engine with ratatui adapters, "pre-1.0 churn") and `vimrealm` (Vim, tuirealm). Others are Helix-like apps or utilities rather than widgets: `havax` (app), `helix-driver` (zsh), `curlicue`. None has Helix selection-first semantics or multi-cursor.

## Proposed `demi-editor` API (as built in the spike)

```rust
pub enum Mode { Insert, Normal, Select }
pub enum SubmitKind { Default /* enter → delivery auto */, FollowUp /* alt+enter */ }
pub enum Outcome { Handled, Ignored, Submit(SubmitKind), Escape, ExternalEditor, Yank(String) }

impl Editor {
    pub fn new(text: &str) -> Self;              // Insert, cursor at end
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> Outcome;
    pub fn text(&self) -> String;  pub fn set_text(&mut self, s: &str);  pub fn clear(&mut self);
    pub fn mode(&self) -> Mode;    pub fn mode_label(&self) -> String;   // "SELECT (n)"
    pub fn cursor(&self) -> (usize, usize);  pub fn selection(&self) -> &Selection;
    pub fn prompt(&self) -> Option<(&PromptKind, &str)>;  pub fn labels(&self) -> Option<…>;
}
pub struct EditorView<'a> { pub editor: &'a Editor, pub border: Color }
impl EditorView<'_> {
    pub fn desired_height(&self, width: u16, max_rows: u16) -> u16;
    pub fn render_with_cursor(self, area: Rect, buf: &mut Buffer) -> Option<Position>;
}
```

How the TUI uses it, when the input has focus: call `handle_key` on every key.
- **`Ignored`:** the key goes to the TOML keymap. This follows Pi's conflict policy: editor bindings win, unclaimed keys fall through. Examples are `tab`, `ctrl+c` and `space` leaders in the future.
- **`Submit(kind)`:** `agents.send(focused, ed.text(), delivery)`, then `ed.clear()` on receipt. A dedicated `steer` key would just be one more `SubmitKind` (e.g. ctrl+enter, which needs the kitty protocol).
- **`Escape`:** goes to the host chain (clear the selected tool row, else interrupt). The editor has already consumed the Escapes that belong to it: Insert, Select, prompt, labels.
- **`ExternalEditor`:** uses the same suspend path as `space a`. Leave the alt screen, write a temp file, run `$EDITOR`, `set_text`, re-init.
- **`Yank(s)`:** the host copies (OSC 52 through zmx, or arboard).
- **Border:** the host picks the border colour from the send mode / agent state; the indicator comes from `mode_label()`.

For the §12 TOML keymap, the next step is to turn the `normal_key` match arms into a `Command` enum plus a default `KeyEvent → Command` table. The inbox "editor" request kind can reuse `Editor` unchanged.
