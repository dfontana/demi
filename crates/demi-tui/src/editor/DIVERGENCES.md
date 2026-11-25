# Editor behaviour: Helix 25.07.1, not Pi helix-mode

The authority is Helix tag **25.07.1**, resolved in `Cargo.lock` to
`a05c151bb6e8e9c65ec390b0ae2afe7a5efd619b`. Both `helix-core` and
`helix-stdx` use that tag. The command layer is implemented here, not linked
from `helix-term` or `helix-view`. This is a tested subset, not a complete
Helix editor.

## Rewritten S6 expectations

All 63 S6 test ids are retained (17 T, 33 R, 8 H, 5 D); none is ignored.
The five ignored Pi cases are **replaced**, not silently enabled with their
old expectations. Other passing S6 cases also needed correction: S6 preserved
Pi's move-only Normal word motions and changed mode to Select for commands
which do not do that in Helix.

Source links below refer to the pinned tag:

- [Core range/cursor invariants](https://github.com/helix-editor/helix/blob/25.07.1/helix-core/src/selection.rs#L310-L376)
  and [selection normalization](https://github.com/helix-editor/helix/blob/25.07.1/helix-core/src/selection.rs#L656-L674).
- [Normal word motions](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L1170-L1214),
  [Select word motions](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L1413-L1460),
  [core word movement](https://github.com/helix-editor/helix/blob/25.07.1/helix-core/src/movement.rs#L168-L275).

| Cases | Helix expectation and source |
| --- | --- |
| T08, D01 | `r B` keeps the block cursor on the replaced grapheme, not one char to its right. `replace` builds one transaction over the selections and exits Select, without an insert-mode cursor step ([commands.rs 1689–1730](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L1689-L1730)). |
| T11, R25, D02, D03 | `w` selects through the word-start **boundary**; its head is exclusive and its cursor is the preceding grapheme. On `alpha beta`, the first `w` selects `alpha `, cursor column 5. On `foo, bar` or `foo\nbar`, it selects `foo`, cursor column 2, stopping before punctuation/newline rather than skipping it. Select mode keeps the original anchor; Normal word motion reanchors on each command. See the core/command word-motion links above. |
| T09, T10 | Helix `gl` goes to the last grapheme **before** the newline, not the newline or EOF. To test newline deletion/joining, T09 now uses `gll` before `d`. S6's `0`/`$` keys are not Helix and are not bound; T10 uses `gh`/`gl`. T10's cursor is column 34, not 35 ([goto_line_end_impl, 807–820](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L807-L820)). |
| T12 | `ge` goes to column zero of the last non-phantom line, not the end of the buffer ([goto_last_line_impl, 3821–3846](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L3821-L3846)). |
| T13, T14 | `gw` skips the current word, alternates forward/backward candidates, skips one-grapheme words, and selects the **whole** target word. Its cursor lands on the word's last grapheme, not the label's first char. At the start of `the dog goes`, labels are `the aag abes`; `ab` selects `goes` ([jump_to_label/jump_to_word, 6640–6827](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L6640-L6827)). |
| R10, R11, R17, H05, H07 | A nonempty selection is not synonymous with Select **mode**. `x`, `miw`, `C` and `,` retain Normal mode. `>`/`<` exit Select. R17's mapped selection excludes the first newly inserted indent but includes the later line's indent: transactions map existing endpoints, not a new whole-line selection ([extend_line_impl, 2693–2729](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L2693-L2729), [indent/unindent, 4856–4914](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L4856-L4914)). |
| R14, D05 | Every Normal/Select range has a grapheme-wide block cursor, including immediately after `v`. `y` in either mode yanks that grapheme, rather than doing nothing ([yank, 4513–4550](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L4513-L4550)). |
| R18–R21, D06 | `*` sets the search pattern from the **current selections** and adds word bounds where appropriate; it neither selects the word under the cursor nor jumps. Whole-word tests explicitly use `miw`, and `n` to move. `N` searches before `range.from()`, not before the cursor at the match's end, so it finds the previous match ([search_selection_impl, 2340–2402](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L2340-L2402), [search_impl, 2133–2209](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L2133-L2209)). |
| R22, H04 | `s` selects **all matches inside the existing selections**, not the first match or every match in an implicitly selected document. Whole-buffer tests explicitly use `%s`. It retains the mode. The prompt previews from its initial snapshot, restores on Escape or invalid regex, and uses smart case and multiline matching ([select_regex, 2070–2091](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/commands.rs#L2070-L2091), [raw_regex_prompt, ui/mod.rs 90–194](https://github.com/helix-editor/helix/blob/25.07.1/helix-term/src/ui/mod.rs#L90-L194)). |
| H08 | `r` replaces every selected grapheme and then exits Select; the replaced range remains selected in Normal mode (same `replace` source as D01). |

Unchanged S6 cases still test inclusive selection deletion, reflow, Unicode
grapheme deletion, before/after-selection insertion, open above/below,
indentation, multi-cursor edits and grouped undo. Additional regressions cover
backwards searches with full regex word-boundary context, smart-case regex
preview, remembered visual columns, insert/append Escape differences,
linewise change, newline indentation, forward-delete range mapping and
internal selection snapshots. These implement the corresponding pinned
commands (`open`, `insert_newline`, `delete_by_selection_insert_mode`) and
`Editor::enter_normal_mode`/`try_restore_indent`; no terminal or live harness
is involved.

## Intentional input-box boundary (not claims about Helix)

- New editors and `clear()` start in Insert mode at the input's end. `set_text`
  preserves mode, cancels pending commands and creates a separately undoable
  replacement. An insert session is one undo step; each completed Normal
  editing command is another. Like Helix, empty changesets (including a
  composed insert/backspace group that cancels itself) create no undo step
  and do not discard redo. A commit stores the final current selection,
  including append-mode cursor restoration on Escape.
- The document has one **protected private CRLF sentinel**, not a user line
  ending. An LF sentinel could join a user's trailing CR into one grapheme,
  moving the cursor backwards and breaking forward-delete range mapping.
  CRLF starts with CR, so it is always a separate grapheme after the input.
  `text()` strips exactly those two private scalars; user CR, CRLF and LF are
  preserved literally through construction, `set_text`, edits and undo/redo.
  Transactions clip deletions to the visible input instead of reusing a
  user's trailing newline as the sentinel. The sentinel supplies the EOF
  block cursor, but the phantom line after it is unreachable in **every
  mode**. Appending at EOF stays there; only newline/open commands add a
  visible line. This differs from Helix's ability to move past a document's
  final line ending. Cursor offsets use Unicode scalar offsets. Selection
  ranges, the primary index and Helix types remain internal to this private
  TUI module; its renderer shares Rope access directly. `Yank` projects a
  selected private terminator
  as LF for linewise yanks, without normalizing any user line endings.
- `enter` / `alt+enter` return `Submit(Default|FollowUp)`. In Insert,
  `shift+enter` / `ctrl+j` run the newline command. `ctrl+g` returns
  `ExternalEditor`; Escape in Normal returns `Escape`; unclaimed keys return
  `Ignored`. These are host intents, never I/O.
- `/` enters Insert and inserts a literal slash for harness slash commands;
  it does not open Helix's search prompt. There are no vim aliases: use
  `gh`/`gl` (or Home/End), not `0`/`$`.
- `y` returns `Yank(String)` for the host to copy. Multiple fragments are
  joined with LF. There is no clipboard I/O, register UI or `p`/`P` paste
  command; `d`/`c` do not perform a system-clipboard yank.
- `paste` is Helix's `paste_bracketed_value` for one terminal paste (count 1):
  CRLF, CR and LF become LF; Insert and Select paste at each cursor and Select
  returns to Normal; Normal pastes before each selection, at line start when
  the text ends with a line ending, and selects the pasted text. The text is
  never dispatched as keys and is one undo step. Unlike typed or `set_text`
  input, pasted line endings are therefore not preserved literally.
- Plain text only: no syntax services, auto-pairs, comments, completion,
  snippets, LSP or syntax-aware indentation. Indent is two spaces, tab width
  four; `o`/`O` and newlines use Helix's plain-text fallback indent level.
- ↑/↓ and Normal/Select `k`/`j` use the editor's word-soft-wrapped rows,
  preserving each cursor's intended display column across short rows and
  explicit newlines. A wrap boundary belongs to the next row, so movement to
  the end of a nonfinal wrapped row clamps to its last grapheme instead.
  Logical line ends (including empty lines and EOF) remain valid targets.
  Horizontal moves, edits and viewport-width changes reset the column goal.
  The module's sizing function supplies the same text width after borders and
  the reserved cursor cell to the navigation viewport; before that, vertical
  movement uses Helix's logical-line fallback. Home/End
  and `gh`/`gl` stay logical-line commands.
- `gw` candidates cover the whole input, not a terminal viewport. Label
  ordering/word selection follow Helix (not Pi helix-mode's proximity order
  and move-only jump). One deliberate correction to upstream 25.07.1: a
  label prefix must have an actual target. With exactly 26 targets, `b`
  cancels immediately instead of hiding every label and swallowing the next
  key (upstream's `outer > labels.len()` accepts the empty group at equality;
  likewise `c` with 52 targets). After the cancel, keys are dispatched
  normally. The shared editor layout and draw helper own wrapping and painting.
  The draw helper returns only the primary terminal cursor;
  secondary block cursors are painted black on cyan in all modes, across wide
  grapheme/tab cells and virtual EOL/EOF cells.
- The implemented key subset is explicit in `normal_key`/`insert_key`. Counts,
  macros, arbitrary registers, Helix's repeat command, search UI/history,
  configurable keymaps and other Helix commands are not implemented. Terminal
  key auto-repeat is a host event-adaptation concern, not that repeat command.
  Unadmitted key codes return `Ignored` without resetting the vertical goal or
  consuming a pending prefix; the TUI routes the outcome. BackTab normalizes to
  Tab locally. Terminal press/repeat filtering and exact Ctrl+H normalization
  remain at the TUI input boundary; this is not a harness-independent editor
  crate or a terminal backend.
