//! Demi's private Helix-behaviour editor for the TUI input boxes.
//!
//! Helix 25.07.1 is the behavioural spec. Demi owns the command map, terminal
//! key routing, soft-wrap layout and ratatui drawing; only Helix core editing
//! primitives are reused. The input-box boundary and intentional differences
//! are recorded in [`DIVERGENCES.md`].
//!
//! Input submissions, external-editor requests, yanks and escapes are returned
//! as [`Outcome`] values for the TUI to route; this module never accesses the
//! daemon, transcript, clipboard or host editor directly.

mod layout;
#[cfg(test)]
mod tests;
mod view;
#[cfg(test)]
pub(crate) use view::draw;
pub(crate) use view::{
    composer_content_width, composer_desired_height, composer_mode, draw_composer, draw_inline,
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use helix_core::doc_formatter::TextFormat;
use helix_core::graphemes::{next_grapheme_boundary, prev_grapheme_boundary};
use helix_core::history::{History, State};
use helix_core::line_ending::{self, line_end_char_index};
use helix_core::movement::{self, Direction, Movement};
use helix_core::text_annotations::TextAnnotations;
use helix_core::textobject::{TextObject, textobject_word};
use helix_core::{
    Position, Range, Rope, RopeSlice, Selection, SmallVec, Tendril, Transaction, chars,
};
use helix_stdx::rope::RopeSliceExt;

/// The indent unit (`>`, `<`, `tab` in Insert).
const INDENT: &str = "  ";
/// Display cells per tab stop, shared by editor operations and visual layout.
pub(crate) const TAB_WIDTH: usize = 4;
/// A separate line-ending grapheme even after a user's CR (CR + LF merges).
const SENTINEL: &str = "\r\n";
const SENTINEL_CHARS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Insert,
    Normal,
    Select,
}

fn plain(key: KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// What the host should do after a key. The editor never touches the
/// clipboard, the transcript or the agent: it reports intent and the TUI
/// acts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Key consumed (text, selection or mode may have changed).
    Handled,
    /// Not the editor's key: offer it to the TUI keymap.
    Ignored,
    /// `enter` / `alt+enter`: the host reads `text()` and sends it. An
    /// accepted submission clears the draft without changing its mode.
    Submit(SubmitKind),
    /// `esc` in Normal mode: the host's to handle (interrupt, unfocus).
    Escape,
    /// `ctrl+g`: the host runs `$EDITOR` on `text()`, then `set_text()`.
    ExternalEditor,
    /// `y`: the host copies this to the system clipboard.
    Yank(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitKind {
    /// `enter`: the agent's default delivery (`auto`).
    Default,
    /// `alt+enter`: queue as a follow-up.
    FollowUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryAction {
    Undo,
    Redo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionEdit {
    Delete,
    Change,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinePlacement {
    Above,
    Below,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndentAction {
    Indent,
    Unindent,
}

#[derive(Clone, Debug)]
enum Pending {
    None,
    G,
    Replace,
    Match,
    MatchObject(TextObject),
    /// `gw`: waiting for the first, then the second label character.
    Label {
        first: Option<usize>,
    },
    Prompt {
        buf: String,
        selection: Selection,
    },
}

/// Owned `gw` labels (text, scalar offset) and an optional typed prefix.
pub(crate) type JumpLabels = (Vec<(String, usize)>, Option<char>);

/// A saved prompt's exact text and selection, not its mode or undo history.
pub(crate) struct StashedPrompt {
    text: String,
    selection: Selection,
}

#[cfg(test)]
impl StashedPrompt {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }
}

pub struct Editor {
    /// Always ends in a protected private CRLF sentinel.
    doc: Rope,
    sel: Selection,
    mode: Mode,
    pending: Pending,
    /// `gw` jump targets, in label order.
    labels: Vec<Range>,
    search: Option<String>,
    history: History,
    /// Uncommitted edit group: (state before the group, composed changes).
    group: Option<(State, Transaction)>,
    /// Entered Insert with `a`: leaving it steps the cursor back (Helix).
    restore_cursor: bool,
    /// Available wrapped-row width from the host's rendered input viewport.
    /// Before the first draw, vertical movement retains Helix's logical fallback.
    viewport_width: Option<usize>,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new("")
    }
}

fn label_alphabet() -> Vec<char> {
    ('a'..='z').collect()
}

/// Helix smart case and line anchors, shared by selection and search.
/// Empty patterns are valid here; each caller decides whether to use them.
fn smart_case_regex(pattern: &str) -> Option<helix_stdx::rope::Regex> {
    helix_stdx::rope::RegexBuilder::new()
        .syntax(
            helix_stdx::rope::Config::new()
                .case_insensitive(!pattern.chars().any(char::is_uppercase))
                .multi_line(true),
        )
        .build(pattern)
        .ok()
}

/// Normalize a line's indentation to Helix's grammar-free fallback level.
fn indentation_for_line(line: RopeSlice<'_>) -> String {
    INDENT.repeat(helix_core::indent::indent_level_for_line(
        line,
        TAB_WIDTH,
        INDENT.len(),
    ))
}

fn fmt() -> TextFormat {
    TextFormat {
        tab_width: TAB_WIDTH as u16,
        ..TextFormat::default()
    }
}

impl Editor {
    /// A new editor in Insert mode with the cursor at the end.
    pub fn new(text: &str) -> Self {
        let doc = Rope::from(format!("{text}{SENTINEL}"));
        let end = doc.len_chars() - SENTINEL_CHARS;
        let mut ed = Self {
            doc,
            sel: Selection::point(end),
            mode: Mode::Insert,
            pending: Pending::None,
            labels: Vec::new(),
            search: None,
            history: History::default(),
            group: None,
            restore_cursor: false,
            viewport_width: None,
        };
        ed.set_sel(Selection::point(end));
        ed
    }

    // ── Host API ────────────────────────────────────────────────────────

    /// The exact input without its private trailing terminator.
    pub fn text(&self) -> String {
        self.body().to_string()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether this editor is currently in Insert mode.
    pub fn is_inserting(&self) -> bool {
        self.mode == Mode::Insert
    }

    /// Reserve host shortcuts only at a fresh Normal-mode command boundary.
    pub fn accepts_global_shortcuts(&self) -> bool {
        self.mode == Mode::Normal && matches!(self.pending, Pending::None)
    }

    /// Sets the rendered text width available to soft-wrap rows, after the
    /// host accounts for the editor border and reserved cursor column.
    /// Until set, vertical movement falls back to Helix's logical lines.
    pub fn set_viewport_width(&mut self, content_width: usize) {
        if self.viewport_width != Some(content_width) {
            self.viewport_width = Some(content_width);
            self.reset_vertical_goal();
        }
    }

    /// Replaces all text (external editor result, history recall); undoable.
    pub fn set_text(&mut self, text: &str) {
        self.replace(0, usize::MAX, text, usize::MAX);
    }

    /// Close the open undo group and drop transient commands before a
    /// separate edit or when leaving this agent's draft.
    pub(crate) fn finish_edit(&mut self) {
        self.reset_vertical_goal();
        self.cancel_pending();
        self.restore_cursor = false;
        self.commit();
    }

    /// Replaces the chars `from..to` of the input with `text` and puts the
    /// cursor `cursor` chars into it (a completion); undoable.
    pub fn replace(&mut self, from: usize, to: usize, text: &str, cursor: usize) {
        self.finish_edit();
        let end = self.body().len_chars();
        let from = from.min(end);
        let to = to.clamp(from, end);
        let cursor = from + cursor.min(text.chars().count());
        self.replace_selected(from, to, text, Selection::point(cursor));
    }

    fn replace_selected(&mut self, from: usize, to: usize, text: &str, selection: Selection) {
        let tx = Transaction::change(
            &self.doc,
            [(from, to, Some(Tendril::from(text)))].into_iter(),
        );
        self.apply(tx.with_selection(selection));
        self.commit();
    }

    pub(crate) fn stash_prompt(&mut self) -> Option<StashedPrompt> {
        let text = self.text();
        if text.trim().is_empty() {
            return None;
        }
        Some(self.take_prompt())
    }

    /// A file-only draft can have a blank or whitespace-only caption.
    pub(crate) fn take_prompt(&mut self) -> StashedPrompt {
        let text = self.text();
        self.finish_edit();
        let selection = self.sel.clone();
        self.replace_selected(0, self.body().len_chars(), "", Selection::point(0));
        StashedPrompt { text, selection }
    }

    pub(crate) fn restore_prompt(&mut self, prompt: StashedPrompt) {
        self.finish_edit();
        self.replace_selected(0, self.body().len_chars(), &prompt.text, prompt.selection);
    }

    /// Helix `paste_bracketed_value`: literal terminal paste with CRLF/CR/LF
    /// normalized to LF. Insert and Select paste at each cursor; Select then
    /// returns to Normal. Normal pastes before each selection (at line start
    /// when the text ends with a line ending) and selects the pasted text.
    /// No characters are dispatched as keys, and one paste is one undo group,
    /// isolated from typing before and after it.
    pub fn paste(&mut self, text: &str) {
        self.finish_edit();
        if text.is_empty() {
            return;
        }
        let linewise = line_ending::get_line_ending_of_str(text).is_some();
        let value = Tendril::from(text.replace("\r\n", "\n").replace('\r', "\n"));
        let len = value.chars().count();
        let doc = self.doc.slice(..);
        let mut offset = 0;
        let mut ranges = SmallVec::with_capacity(self.sel.len());
        let tx = Transaction::change_by_selection(&self.doc, &self.sel, |r| {
            let r = self.clip(*r);
            let at = match (self.mode, linewise) {
                (Mode::Insert | Mode::Select, _) => r.cursor(doc),
                (Mode::Normal, true) => doc.line_to_char(doc.char_to_line(r.from())),
                (Mode::Normal, false) => r.from(),
            };
            ranges.push(Range::new(offset + at, offset + at + len).with_direction(r.direction()));
            offset += len;
            (at, at, Some(value.clone()))
        });
        let tx = if self.mode == Mode::Normal {
            tx.with_selection(Selection::new(ranges, self.sel.primary_index()))
        } else {
            tx
        };
        self.apply(tx);
        self.commit();
        self.exit_select();
    }

    /// Mode indicator for the border: `INSERT`, `NORMAL`, `SELECT (n)`.
    pub(crate) fn mode_label(&self) -> String {
        match self.mode {
            Mode::Insert => "INSERT".into(),
            Mode::Normal => "NORMAL".into(),
            Mode::Select => {
                let r = self.clip(self.sel.primary());
                format!("SELECT ({})", r.len())
            }
        }
    }

    /// The mini-prompt (`s`), if open.
    fn prompt(&self) -> Option<&str> {
        match &self.pending {
            Pending::Prompt { buf, .. } => Some(buf.as_str()),
            _ => None,
        }
    }

    /// Active `gw` labels as (label, char offset of the word), and the
    /// typed first character, if any.
    pub fn labels(&self) -> Option<JumpLabels> {
        let Pending::Label { first } = self.pending else {
            return None;
        };
        let a = label_alphabet();
        let labels = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let l: String = [a[i / a.len()], a[i % a.len()]].iter().collect();
                (l, r.from())
            })
            .collect();
        Some((labels, first.map(|i| a[i])))
    }

    /// Secondary block-cursor offsets for the renderer. The primary cursor is
    /// returned separately by `cursor_offset` for the terminal to draw.
    pub(crate) fn secondary_cursors(&self) -> impl Iterator<Item = usize> + '_ {
        let primary = self.sel.primary_index();
        let end = self.input_end();
        self.sel
            .iter()
            .enumerate()
            .filter(move |(index, _)| *index != primary)
            .map(move |(_, range)| range.cursor(self.doc.slice(..)).min(end))
    }

    #[cfg(test)]
    fn selection_snapshot(&self) -> Vec<(usize, usize, usize)> {
        let end = self.input_end();
        self.sel
            .iter()
            .map(|range| {
                (
                    range.anchor.min(end),
                    range.head.min(end),
                    range.cursor(self.doc.slice(..)).min(end),
                )
            })
            .collect()
    }

    /// Internal rendering access, including the private trailing terminator.
    pub(crate) fn rope(&self) -> &Rope {
        &self.doc
    }

    /// Primary block cursor as a char offset.
    pub fn cursor_offset(&self) -> usize {
        self.sel
            .primary()
            .cursor(self.doc.slice(..))
            .min(self.input_end())
    }

    /// Primary cursor as logical (line, char column), for test assertions.
    #[cfg(test)]
    fn cursor(&self) -> (usize, usize) {
        let p = self.cursor_offset();
        let line = self.doc.char_to_line(p);
        (line, p - self.doc.line_to_char(line))
    }

    /// Text of the primary selection outside Insert mode, for test assertions.
    #[cfg(test)]
    fn selection_text(&self) -> Option<String> {
        (!self.is_inserting()).then(|| {
            self.clip(self.sel.primary())
                .fragment(self.doc.slice(..))
                .into()
        })
    }

    /// Whether `off` is inside a selection that is wider than the cursor.
    pub(crate) fn is_selected(&self, off: usize) -> bool {
        let text = self.doc.slice(..);
        self.mode != Mode::Insert
            && self
                .sel
                .iter()
                .any(|r| !r.is_single_grapheme(text) && r.from() <= off && off < r.to())
    }

    // ── Internals ───────────────────────────────────────────────────────

    fn input_end(&self) -> usize {
        self.doc.len_chars() - SENTINEL_CHARS
    }

    fn body(&self) -> RopeSlice<'_> {
        self.doc.slice(..self.input_end())
    }

    /// A range without the buffer's trailing newline.
    fn clip(&self, r: Range) -> Range {
        let end = self.input_end();
        Range::new(r.anchor.min(end), r.head.min(end))
    }

    fn movement(&self) -> Movement {
        if self.mode == Mode::Select {
            Movement::Extend
        } else {
            Movement::Move
        }
    }

    /// Helix `Document::set_selection`, bounded to the visible input. The
    /// sentinel supplies the EOF block cursor, but the phantom line after it
    /// is never a cursor target, in any mode.
    fn set_sel(&mut self, sel: Selection) {
        let len = self.doc.len_chars();
        let end = self.input_end();
        self.sel = sel
            .transform(|mut r| {
                r.anchor = r.anchor.min(len);
                r.head = r.head.min(len);
                if r.is_empty() && r.head == len {
                    r.anchor = end;
                    r.head = end;
                }
                r
            })
            .ensure_invariants(self.doc.slice(..));
    }

    /// Helix `Document::apply`: change the text, then map the selection
    /// through the changes (or take the transaction's own).
    fn apply(&mut self, tx: Transaction) {
        let selection = tx.selection().cloned();
        let end = self.body().len_chars();
        // Never consume or insert beyond the private sentinel. In particular,
        // don't infer its identity from a final newline after deletion: that
        // newline may belong to the user and must remain in text().
        let tx = Transaction::change(
            &self.doc,
            tx.changes_iter()
                .map(|(from, to, insert)| (from.min(end), to.min(end), insert)),
        );
        // Like Helix Document::apply_impl, selection-only transactions do not
        // start an edit group or branch history (and so cannot erase redo).
        if tx.changes().is_empty() {
            if let Some(sel) = selection {
                self.set_sel(sel);
            }
            return;
        }
        self.reset_vertical_goal();
        let before = State {
            doc: self.doc.clone(),
            selection: self.sel.clone(),
        };
        let old = self.sel.clone();
        if !tx.apply(&mut self.doc) {
            return;
        }
        self.set_sel(selection.unwrap_or_else(|| old.map(tx.changes())));
        self.reset_vertical_goal();
        self.group = Some(match self.group.take() {
            Some((st, acc)) => (st, acc.compose(tx)),
            None => (before, tx),
        });
    }

    fn commit(&mut self) {
        if let Some((state, tx)) = self.group.take()
            && !tx.changes().is_empty()
        {
            // Escape may restore an append cursor after the last text edit.
            // History must capture that final selection, not apply()'s one.
            let tx = tx.with_selection(self.sel.clone());
            self.history.commit_revision(&tx, &state);
        }
    }

    /// Helix `undo` / `redo`.
    fn undo_redo(&mut self, action: HistoryAction) {
        self.commit();
        let tx = match action {
            HistoryAction::Undo => self.history.undo(),
            HistoryAction::Redo => self.history.redo(),
        }
        .cloned();
        if let Some(tx) = tx {
            tx.apply(&mut self.doc);
            let sel = tx
                .selection()
                .cloned()
                .unwrap_or_else(|| self.sel.clone().map(tx.changes()));
            self.set_sel(sel);
            self.reset_vertical_goal();
        }
    }

    fn transform(&mut self, f: impl Fn(RopeSlice, Range) -> Range) {
        let text = self.doc.slice(..);
        let sel = self.sel.clone().transform(|r| f(text, r));
        self.set_sel(sel);
    }

    /// Clear visual goals without changing the pre-viewport logical fallback.
    fn reset_vertical_goal(&mut self) {
        if self.viewport_width.is_some() {
            self.sel = self.sel.clone().transform(|mut range| {
                range.old_visual_position = None;
                range
            });
        }
    }

    /// `move_char_*`, `move_visual_line_*` / their `extend_` variants.
    fn move_by(&mut self, axis: Axis, dir: Direction) {
        let behaviour = self.movement();
        if axis == Axis::Vertical
            && let Some(width) = self.viewport_width
        {
            let visual_rows = layout::rows(self, width);
            let text = self.doc.slice(..);
            let mut ranges = SmallVec::with_capacity(self.sel.len());
            for range in self.sel.iter() {
                let cursor = range.cursor(text);
                let goal = range.old_visual_position.map_or_else(
                    || {
                        layout::cursor_location(self, &visual_rows, cursor)
                            .map_or(0, |(_, column)| column)
                    },
                    |(_, column)| column as usize,
                );
                let target = layout::cursor_location(self, &visual_rows, cursor)
                    .and_then(|(row, _)| {
                        let target_row = match dir {
                            Direction::Backward => row.saturating_sub(1),
                            Direction::Forward => row.saturating_add(1).min(visual_rows.len() - 1),
                        };
                        if target_row == row {
                            Some(cursor)
                        } else {
                            layout::position_at_column(&visual_rows, target_row, goal)
                        }
                    })
                    .unwrap_or_else(|| {
                        let mut ann = TextAnnotations::default();
                        movement::move_vertically(text, *range, dir, 1, behaviour, &fmt(), &mut ann)
                            .cursor(text)
                    });
                let mut moved = range.put_cursor(text, target, self.mode == Mode::Select);
                // Keep the goal on its range: normalization may sort or merge
                // cursors, so parallel index-based goals would be misassigned.
                moved.old_visual_position = Some((0, goal.min(u32::MAX as usize) as u32));
                ranges.push(moved);
            }
            self.set_sel(Selection::new(ranges, self.sel.primary_index()));
            return;
        }
        self.transform(|text, r| {
            let mut ann = TextAnnotations::default();
            match axis {
                Axis::Vertical => {
                    movement::move_vertically(text, r, dir, 1, behaviour, &fmt(), &mut ann)
                }
                Axis::Horizontal => {
                    movement::move_horizontally(text, r, dir, 1, behaviour, &fmt(), &mut ann)
                }
            }
        });
    }

    /// `move_next_word_start` etc., or `extend_…` in Select (Helix
    /// `extend_word_impl`).
    fn word(&mut self, f: fn(RopeSlice, Range, usize) -> Range) {
        let extend = self.mode == Mode::Select;
        self.transform(|text, r| {
            let word = f(text, r, 1);
            if extend {
                r.put_cursor(text, word.cursor(text), true)
            } else {
                word
            }
        });
    }

    fn put_cursor(&mut self, at: impl Fn(RopeSlice, Range) -> usize) {
        let extend = self.mode == Mode::Select;
        self.transform(|text, r| r.put_cursor(text, at(text, r), extend));
    }

    /// `goto_line_start`.
    fn line_start(text: RopeSlice, r: Range) -> usize {
        text.line_to_char(r.cursor_line(text))
    }

    /// `goto_line_end`: the last grapheme before the line ending.
    fn line_end(text: RopeSlice, r: Range) -> usize {
        let line = r.cursor_line(text);
        let start = text.line_to_char(line);
        prev_grapheme_boundary(text, line_end_char_index(&text, line)).max(start)
    }

    /// `goto_last_line`: the start of the last line (a final empty line
    /// doesn't count).
    fn last_line(text: RopeSlice, _: Range) -> usize {
        let n = text.len_lines();
        let line = if text.line(n - 1).len_chars() == 0 {
            n.saturating_sub(2)
        } else {
            n - 1
        };
        text.line_to_char(line)
    }

    fn exit_select(&mut self) {
        if self.mode == Mode::Select {
            self.mode = Mode::Normal;
        }
    }

    /// `insert_mode`: the cursor goes to the start of each selection.
    fn insert_mode(&mut self) {
        self.mode = Mode::Insert;
        self.transform(|_, r| Range::new(r.to(), r.from()));
    }

    /// `append_mode`: the cursor goes after each selection.
    fn append_mode(&mut self) {
        self.mode = Mode::Insert;
        self.restore_cursor = true;
        // Appending at EOF stays before the private sentinel; only explicit
        // newline/open commands may add a visible line.
        self.transform(|text, r| Range::new(r.from(), next_grapheme_boundary(text, r.to())));
    }

    /// Helix `Editor::enter_normal_mode` from Insert.
    fn insert_to_normal(&mut self) {
        self.mode = Mode::Normal;
        self.restore_blank_indent();
        if std::mem::take(&mut self.restore_cursor) {
            self.transform(|text, r| {
                let mut head = r.to();
                if r.head > r.anchor {
                    head = prev_grapheme_boundary(text, head);
                }
                Range::new(r.from(), head)
            });
        }
        self.commit();
    }

    /// Helix `try_restore_indent`: discard auto-indent when an insert
    /// session did nothing but add a blank line.
    fn restore_blank_indent(&mut self) {
        use helix_core::Operation;
        let Some((_, tx)) = &self.group else {
            return;
        };
        let text = self.doc.slice(..);
        let r = self.sel.primary();
        let pos = r.cursor(text);
        let line_end = line_end_char_index(&text, r.cursor_line(text));
        let blank = match tx.changes().changes() {
            [
                Operation::Retain(at),
                Operation::Insert(s),
                Operation::Retain(_),
            ] => {
                at + s.len() == pos
                    && s.starts_with('\n')
                    && s.chars().all(char::is_whitespace)
                    && pos == line_end
            }
            _ => false,
        };
        if blank {
            let tx = Transaction::delete_by_selection(&self.doc, &self.sel, |r| {
                (text.line_to_char(r.cursor_line(text)), pos)
            });
            self.apply(tx);
        }
    }

    /// `select_mode`.
    fn select_mode(&mut self) {
        self.transform(|text, r| {
            if r.is_empty() && r.head == text.len_chars() {
                Range::new(prev_grapheme_boundary(text, r.anchor), r.head)
            } else {
                r
            }
        });
        self.mode = Mode::Select;
    }

    /// Helix `insert_char` (no auto-pairs): insert at every cursor.
    fn insert_str(&mut self, s: &str) {
        let cursors = self.sel.clone().cursors(self.doc.slice(..));
        let tx = Transaction::insert(&self.doc, &cursors, Tendril::from(s));
        self.apply(tx);
    }

    /// Helix `insert_newline`, without syntax/comment/auto-pair services:
    /// trim trailing whitespace, inherit the fallback indent, and preserve
    /// insert-versus-append range direction.
    fn insert_newline(&mut self) {
        let text = self.doc.slice(..);
        let sel = self.sel.clone();
        let mut ranges = SmallVec::new();
        let mut offset = 0isize;
        let mut last_pos = 0;
        let tx = Transaction::change_by_selection(&self.doc, &sel, |r| {
            let pos = r.cursor(text);
            let line = r.cursor_line(text);
            let start = text.line_to_char(line);
            let non_whitespace = text.slice(start..pos).last_non_whitespace_char();
            let (from, to, insertion) = if let Some(i) = non_whitespace {
                let from = (start + i + 1).clamp(last_pos, pos);
                last_pos = pos;
                let indent = indentation_for_line(text.line(line));
                (from, pos, format!("\n{indent}"))
            } else {
                // A whitespace-only line becomes empty; its indent moves to
                // the new line, even when the cursor was part-way through it.
                (start, start, "\n".into())
            };
            let local = insertion.chars().count() as isize - (to - from) as isize;
            let anchor = if pos > r.anchor {
                r.anchor as isize + offset
            } else {
                r.anchor as isize + local + offset
            };
            let head = r.head as isize + local + offset;
            ranges.push(Range::new(anchor as usize, head as usize));
            offset += local;
            (from, to, Some(insertion.into()))
        });
        self.apply(tx.with_selection(Selection::new(ranges, sel.primary_index())));
    }

    /// `delete_char_backward`: a whole indent unit inside leading
    /// whitespace, otherwise one grapheme.
    fn delete_backward(&mut self) {
        let text = self.doc.slice(..);
        let unit = INDENT.len();
        let tx = Transaction::delete_by_selection(&self.doc, &self.sel, |r| {
            let pos = r.cursor(text);
            if pos == 0 {
                return (pos, pos);
            }
            let line_start = text.line_to_char(r.cursor_line(text));
            let frag: String = text.slice(line_start..pos).chars().collect();
            if !frag.is_empty() && frag.chars().all(|c| c == ' ' || c == '\t') {
                if frag.ends_with('\t') {
                    return (prev_grapheme_boundary(text, pos), pos);
                }
                let width: usize = frag
                    .chars()
                    .map(|c| if c == '\t' { TAB_WIDTH } else { 1 })
                    .sum();
                let mut drop = width % unit;
                if drop == 0 {
                    drop = unit;
                }
                let spaces = frag
                    .chars()
                    .rev()
                    .take(drop)
                    .take_while(|c| *c == ' ')
                    .count();
                (pos - spaces, pos)
            } else {
                (prev_grapheme_boundary(text, pos), pos)
            }
        });
        self.apply(tx);
    }

    /// `delete_char_forward` (never the trailing newline).
    fn delete_forward(&mut self) {
        let text = self.doc.slice(..);
        let end = self.input_end();
        let mut ranges = SmallVec::new();
        let tx = Transaction::delete_by_selection(&self.doc, &self.sel, |r| {
            let pos = r.cursor(text);
            let to = next_grapheme_boundary(text, pos).min(end).max(pos);
            let mut r = *r;
            if to > pos && r.head > r.anchor {
                // Helix delete_by_selection_insert_mode: keep an appended
                // selection from shrinking as text moves left under it.
                r.head += 1;
            }
            ranges.push(r);
            (pos, to)
        });
        let sel = Selection::new(ranges, self.sel.primary_index()).map(tx.changes());
        self.apply(tx.with_selection(sel));
    }

    /// Whether every selection covers whole lines (Helix
    /// `selection_is_linewise`).
    fn linewise(&self) -> bool {
        let text = self.doc.slice(..);
        self.sel.iter().all(|r| {
            let (a, b) = r.line_range(text);
            r.from() == text.line_to_char(a)
                && r.to() == text.line_to_char((b + 1).min(text.len_lines()))
        })
    }

    /// `delete_selection` / `change_selection`.
    fn delete_selection(&mut self, edit: SelectionEdit) {
        let whole_lines = self.linewise();
        let sel = self.sel.clone();
        let deletes_all = sel.iter().map(|r| r.len()).sum::<usize>() == self.doc.len_chars();
        let tx = Transaction::delete_by_selection(&self.doc, &sel, |r| (r.from(), r.to()));
        self.apply(tx);
        if edit == SelectionEdit::Delete {
            self.exit_select();
        } else if whole_lines && !deletes_all {
            self.open(LinePlacement::Above);
        } else {
            // When all visible text was removed, the protected sentinel
            // supplies the line Helix's linewise-change open_above would add.
            self.mode = Mode::Insert;
        }
    }

    /// `open_below` / `open_above`, copying the line's indentation (Helix's
    /// heuristic for text without a grammar).
    fn open(&mut self, placement: LinePlacement) {
        self.mode = Mode::Insert;
        let text = self.doc.slice(..);
        let mut ranges: SmallVec<[Range; 1]> = SmallVec::new();
        let mut offs = 0;
        let sel = self.sel.clone();
        let tx = Transaction::change_by_selection(&self.doc, &sel, |r| {
            let line = text.char_to_line(match placement {
                LinePlacement::Below => prev_grapheme_boundary(text, r.to()),
                LinePlacement::Above => r.from(),
            });
            let new_line = match placement {
                LinePlacement::Below => line + 1,
                LinePlacement::Above => line,
            };
            let indent = indentation_for_line(text.line(line));
            let (at, nl) = if new_line == 0 {
                (0, 0)
            } else {
                (line_end_char_index(&text, new_line - 1), 1)
            };
            let insert = if new_line == 0 {
                format!("{indent}\n")
            } else {
                format!("\n{indent}")
            };
            ranges.push(Range::point(offs + at + nl + indent.chars().count()));
            offs += insert.chars().count();
            (at, at, Some(insert.into()))
        });
        let tx = tx.with_selection(Selection::new(ranges, sel.primary_index()));
        self.apply(tx);
    }

    /// `replace`: every grapheme of every selection becomes `ch`.
    fn replace_with(&mut self, ch: &str) {
        let text = self.doc.slice(..);
        let sel = self.sel.clone();
        let tx = Transaction::change_by_selection(&self.doc, &sel, |r| {
            if r.is_empty() {
                return (r.from(), r.to(), None);
            }
            let n = r.slice(text).graphemes().count();
            (r.from(), r.to(), Some(ch.repeat(n).into()))
        });
        self.apply(tx);
        self.exit_select();
    }

    /// `extend_line_below`.
    fn extend_line_below(&mut self) {
        self.transform(|text, r| {
            let (first, last) = r.line_range(text);
            let start = text.line_to_char(first);
            let end = text.line_to_char((last + 1).min(text.len_lines()));
            if r.from() == start && r.to() == end {
                Range::new(start, text.line_to_char((last + 2).min(text.len_lines())))
            } else {
                Range::new(start, end)
            }
        });
    }

    /// `indent` / `unindent`, by two spaces; blank lines are skipped.
    fn indent(&mut self, action: IndentAction) {
        let text = self.doc.slice(..);
        let unit = INDENT.len();
        let changes = self
            .sel
            .line_ranges(text)
            .flat_map(|(start, end)| start..=end)
            .filter_map(|l| {
                let line = text.line(l);
                let s = text.line_to_char(l);
                if action == IndentAction::Indent {
                    let blank = line.chars().all(char::is_whitespace);
                    (!blank).then(|| (s, s, Some(Tendril::from(INDENT))))
                } else {
                    let (mut width, mut pos) = (0, 0);
                    for c in line.chars() {
                        match c {
                            ' ' => width += 1,
                            '\t' => width = (width / TAB_WIDTH + 1) * TAB_WIDTH,
                            _ => break,
                        }
                        pos += 1;
                        if width >= unit {
                            break;
                        }
                    }
                    (pos > 0).then_some((s, s + pos, None))
                }
            });
        let tx = Transaction::change(&self.doc, changes);
        self.apply(tx);
        self.exit_select();
    }

    /// `search_selection_detect_word_boundaries` (`*`): the selections
    /// become the search pattern. It doesn't move.
    fn search_selection(&mut self) {
        let text = self.doc.slice(..);
        let at_start = |i: usize| {
            i < text.len_chars()
                && chars::char_is_word(text.char(i))
                && (i == 0 || !chars::char_is_word(text.char(i - 1)))
        };
        let at_end = |i: usize| {
            i > 0
                && i < text.len_chars()
                && chars::char_is_word(text.char(i - 1))
                && !chars::char_is_word(text.char(i))
        };
        let mut pats: Vec<String> = Vec::new();
        for r in self.sel.iter() {
            let p = format!(
                "{}{}{}",
                if at_start(r.from()) { "\\b" } else { "" },
                helix_core::regex::escape(&r.fragment(text)),
                if at_end(r.to()) { "\\b" } else { "" }
            );
            if !pats.contains(&p) {
                pats.push(p);
            }
        }
        self.search = Some(pats.join("|"));
    }

    /// `search_next` / `search_prev` (`extend_` in Select): smart case,
    /// wrapping around.
    fn search(&mut self, direction: Direction) {
        let Some(query) = self.search.clone() else {
            return;
        };
        let Some(re) = smart_case_regex(&query) else {
            return;
        };
        let text = self.doc.slice(..);
        let primary = self.sel.primary();
        let start = self.doc.char_to_byte(match direction {
            Direction::Forward => primary.to(),
            Direction::Backward => primary.from(),
        });
        let found = match direction {
            Direction::Forward => re
                .find(text.regex_input_at_bytes(start..))
                .or_else(|| re.find(text.regex_input())),
            Direction::Backward => re
                .find_iter(text.regex_input_at_bytes(..start))
                .last()
                .or_else(|| re.find_iter(text.regex_input_at_bytes(start..)).last()),
        };
        let Some(m) = found else { return };
        let (a, b) = (text.byte_to_char(m.start()), text.byte_to_char(m.end()));
        if b == 0 {
            return;
        }
        let range = Range::new(a, b).with_direction(primary.direction());
        let sel = if self.mode == Mode::Select {
            self.sel.clone().push(range)
        } else {
            self.sel.clone().replace(self.sel.primary_index(), range)
        };
        self.set_sel(sel);
    }

    /// `select_regex` (`s`): the matches inside the selections.
    fn select_regex(&mut self, pat: &str) {
        if pat.is_empty() {
            return;
        }
        let Some(re) = smart_case_regex(pat) else {
            return;
        };
        if let Some(sel) =
            helix_core::selection::select_on_matches(self.doc.slice(..), &self.sel, &re)
        {
            self.set_sel(sel);
        }
    }

    /// `copy_selection_on_next_line` (`C`): a copy of each selection on
    /// the next line where the same columns exist (shorter lines are
    /// skipped).
    #[allow(deprecated)] // Same visual-column primitives as Helix's command.
    fn copy_selection_down(&mut self) {
        use helix_core::{pos_at_visual_coords, visual_coords_at_pos};
        let text = self.doc.slice(..);
        let mut ranges: SmallVec<[Range; 1]> = SmallVec::new();
        ranges.extend_from_slice(self.sel.ranges());
        let mut primary = 0;
        for r in self.sel.iter() {
            let is_primary = *r == self.sel.primary();
            let (head, anchor) = if r.anchor < r.head {
                (r.head - 1, r.anchor)
            } else {
                (r.head, r.anchor.saturating_sub(1))
            };
            let hp = visual_coords_at_pos(text, head, TAB_WIDTH);
            let ap = visual_coords_at_pos(text, anchor, TAB_WIDTH);
            let height = hp.row.max(ap.row) - hp.row.min(ap.row) + 1;
            if is_primary {
                primary = ranges.len();
            }
            ranges.push(*r);
            let mut i = 0;
            loop {
                let offset = (i + 1) * height;
                let (arow, hrow) = (ap.row + offset, hp.row + offset);
                if arow >= text.len_lines() || hrow >= text.len_lines() {
                    break;
                }
                let a = pos_at_visual_coords(text, Position::new(arow, ap.col), TAB_WIDTH);
                let h = pos_at_visual_coords(text, Position::new(hrow, hp.col), TAB_WIDTH);
                if visual_coords_at_pos(text, a, TAB_WIDTH).col == ap.col
                    && visual_coords_at_pos(text, h, TAB_WIDTH).col == hp.col
                {
                    if is_primary {
                        primary = ranges.len();
                    }
                    ranges.push(Range::point(a).put_cursor(text, h, true));
                    break;
                }
                i += 1;
            }
        }
        self.set_sel(Selection::new(ranges, primary));
    }

    /// `goto_word` (`gw`): two-letter labels on words of at least two
    /// word characters, alternating after and before the cursor.
    fn word_labels(&self) -> Vec<Range> {
        let text = self.doc.slice(..);
        let limit = label_alphabet().len().pow(2);
        let (start, end) = (0, text.len_chars());
        let cursor = self.sel.primary().cursor(text);
        let mut fwd = Range::point(cursor);
        let mut rev = Range::point(cursor);
        if text.get_char(cursor).is_some_and(|c| !c.is_whitespace()) {
            let w = movement::move_next_word_end(text, fwd, 1);
            if w.anchor == cursor {
                fwd = w;
            }
            let w = movement::move_prev_word_start(text, rev, 1);
            if w.anchor == next_grapheme_boundary(text, cursor) {
                rev = w;
            }
        }
        let two_word_chars = |s: RopeSlice, rev: bool| {
            let g: Vec<String> = if rev {
                s.graphemes_rev().take(2).map(|g| g.to_string()).collect()
            } else {
                s.graphemes().take(2).map(|g| g.to_string()).collect()
            };
            g.len() == 2 && g.iter().all(|g| g.chars().all(chars::char_is_word))
        };
        let mut words = Vec::new();
        'outer: loop {
            let mut changed = false;
            while fwd.head < end {
                fwd = movement::move_next_word_end(text, fwd, 1);
                if !two_word_chars(text.slice(..fwd.head), true) {
                    continue;
                }
                changed = true;
                fwd.anchor += text
                    .chars_at(fwd.anchor)
                    .take_while(|&c| !chars::char_is_word(c))
                    .count();
                words.push(fwd);
                if words.len() == limit {
                    break 'outer;
                }
                break;
            }
            while rev.head > start {
                rev = movement::move_prev_word_start(text, rev, 1);
                if !two_word_chars(text.slice(rev.head..), false) {
                    continue;
                }
                changed = true;
                rev.anchor -= text
                    .chars_at(rev.anchor)
                    .reversed()
                    .take_while(|&c| !chars::char_is_word(c))
                    .count();
                words.push(rev);
                if words.len() == limit {
                    break 'outer;
                }
                break;
            }
            if !changed {
                break;
            }
        }
        words
    }

    fn jump_to_label(&mut self, i: usize) {
        let Some(&range) = self.labels.get(i) else {
            return;
        };
        let range = if self.mode == Mode::Select {
            let p = self.sel.primary();
            let anchor = if range.anchor < range.head {
                range.anchor.min(p.from())
            } else {
                range.anchor.max(p.to())
            };
            Range::new(anchor, range.head)
        } else {
            range.with_direction(Direction::Forward)
        };
        self.set_sel(range.into());
    }

    // ── Keys ────────────────────────────────────────────────────────────

    pub fn handle_key(&mut self, mut key: KeyEvent) -> Outcome {
        // BackTab is a terminal spelling of Tab for the editor. Keep this
        // normalization here so all editor call sites share the same map.
        if key.code == KeyCode::BackTab {
            key.code = KeyCode::Tab;
        }
        // Unsupported terminal keys must not reset a vertical goal or eat a
        // pending command prefix. The host can still route them afterwards.
        if !matches!(
            key.code,
            KeyCode::Char(_)
                | KeyCode::Enter
                | KeyCode::Esc
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Tab
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
        ) {
            return Outcome::Ignored;
        }

        let vertical = matches!(&self.pending, Pending::None)
            && match self.mode {
                Mode::Insert => matches!(key.code, KeyCode::Up | KeyCode::Down),
                Mode::Normal | Mode::Select => {
                    plain(key)
                        && matches!(
                            key.code,
                            KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k')
                        )
                }
            };
        if !vertical {
            self.reset_vertical_goal();
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
            self.cancel_pending();
            return Outcome::ExternalEditor;
        }
        if let Some(out) = self.pending_key(key) {
            return out;
        }
        if self.mode == Mode::Insert {
            return self.insert_key(key);
        }
        let out = self.normal_key(key);
        if self.mode != Mode::Insert {
            // Helix records history after each Normal-mode command.
            self.commit();
        }
        out
    }

    fn cancel_pending(&mut self) {
        if let Pending::Prompt { selection, .. } =
            std::mem::replace(&mut self.pending, Pending::None)
        {
            self.set_sel(selection);
        }
    }

    /// A key that completes a pending multi-key command.
    fn pending_key(&mut self, key: KeyEvent) -> Option<Outcome> {
        let c = match key.code {
            KeyCode::Char(c) if plain(key) => Some(c),
            _ => None,
        };
        match std::mem::replace(&mut self.pending, Pending::None) {
            Pending::None => return None,
            Pending::G => match c {
                Some('g') => self.put_cursor(|_, _| 0),
                Some('e') => self.put_cursor(Self::last_line),
                Some('h') => self.put_cursor(Self::line_start),
                Some('l') => self.put_cursor(Self::line_end),
                Some('w') => {
                    self.labels = self.word_labels();
                    if !self.labels.is_empty() {
                        self.pending = Pending::Label { first: None };
                    }
                }
                _ => {}
            },
            Pending::Replace => {
                let ch = match key.code {
                    KeyCode::Char(c) if plain(key) => Some(c.to_string()),
                    KeyCode::Enter => Some("\n".into()),
                    KeyCode::Tab => Some("\t".into()),
                    _ => None,
                };
                if let Some(ch) = ch {
                    self.replace_with(&ch);
                    self.commit();
                }
            }
            Pending::Match => match c {
                Some('i') => self.pending = Pending::MatchObject(TextObject::Inside),
                Some('a') => self.pending = Pending::MatchObject(TextObject::Around),
                _ => {}
            },
            Pending::MatchObject(obj) => {
                if let Some(c @ ('w' | 'W')) = c {
                    self.transform(|text, r| textobject_word(text, r, obj, 1, c == 'W'));
                }
            }
            Pending::Label { first } => {
                let a = label_alphabet();
                let idx = c.and_then(|c| a.iter().position(|&x| x == c));
                match (first, idx) {
                    // A prefix must name an actual target, not an empty group
                    // just beyond the last label (e.g. `b` for 26 targets).
                    (None, Some(i)) if i * a.len() < self.labels.len() => {
                        self.pending = Pending::Label { first: Some(i) };
                    }
                    (Some(outer), Some(inner)) => self.jump_to_label(outer * a.len() + inner),
                    _ => {}
                }
            }
            Pending::Prompt { mut buf, selection } => {
                match key.code {
                    KeyCode::Esc => self.set_sel(selection),
                    KeyCode::Enter => {
                        if !buf.is_empty() {
                            self.set_sel(selection);
                            self.select_regex(&buf);
                            self.search = Some(buf);
                        }
                    }
                    _ => {
                        let changed = match key.code {
                            KeyCode::Backspace => buf.pop().is_some(),
                            KeyCode::Char(c) if plain(key) => {
                                buf.push(c);
                                true
                            }
                            _ => false,
                        };
                        // Helix's regex prompt always previews from its initial
                        // selection, not from the previous preview's matches.
                        if changed && !buf.is_empty() {
                            self.set_sel(selection.clone());
                            self.select_regex(&buf);
                        }
                        self.pending = Pending::Prompt { buf, selection };
                    }
                }
            }
        }
        Some(Outcome::Handled)
    }

    fn insert_key(&mut self, key: KeyEvent) -> Outcome {
        match key.code {
            KeyCode::Esc => self.insert_to_normal(),
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => {
                return Outcome::Submit(SubmitKind::FollowUp);
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => self.insert_newline(),
            KeyCode::Enter => return Outcome::Submit(SubmitKind::Default),
            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.insert_newline();
            }
            KeyCode::Char(_) if !plain(key) => return Outcome::Ignored,
            KeyCode::Char(c) => self.insert_str(c.encode_utf8(&mut [0; 4])),
            KeyCode::Tab => self.insert_str(INDENT),
            KeyCode::Backspace => self.delete_backward(),
            KeyCode::Delete => self.delete_forward(),
            KeyCode::Left => self.move_by(Axis::Horizontal, Direction::Backward),
            KeyCode::Right => self.move_by(Axis::Horizontal, Direction::Forward),
            KeyCode::Up => self.move_by(Axis::Vertical, Direction::Backward),
            KeyCode::Down => self.move_by(Axis::Vertical, Direction::Forward),
            KeyCode::Home => self.put_cursor(Self::line_start),
            // Insert-mode `end` is `goto_line_end_newline`: after the last char.
            KeyCode::End => {
                self.put_cursor(|text, r| line_end_char_index(&text, r.cursor_line(text)))
            }
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }

    fn normal_key(&mut self, key: KeyEvent) -> Outcome {
        use KeyCode::*;
        if !plain(key) {
            return match key.code {
                Enter if key.modifiers.contains(KeyModifiers::ALT) => {
                    Outcome::Submit(SubmitKind::FollowUp)
                }
                _ => Outcome::Ignored,
            };
        }
        let select = self.mode == Mode::Select;
        match key.code {
            Esc if select => self.exit_select(),
            Esc => return Outcome::Escape,
            Enter => return Outcome::Submit(SubmitKind::Default),
            Char('h') | Left => self.move_by(Axis::Horizontal, Direction::Backward),
            Char('l') | Right => self.move_by(Axis::Horizontal, Direction::Forward),
            Char('j') | Down => self.move_by(Axis::Vertical, Direction::Forward),
            Char('k') | Up => self.move_by(Axis::Vertical, Direction::Backward),
            Char('w') => self.word(movement::move_next_word_start),
            Char('b') => self.word(movement::move_prev_word_start),
            Char('e') => self.word(movement::move_next_word_end),
            Char('W') => self.word(movement::move_next_long_word_start),
            Char('B') => self.word(movement::move_prev_long_word_start),
            Char('E') => self.word(movement::move_next_long_word_end),
            Home => self.put_cursor(Self::line_start),
            End => self.put_cursor(Self::line_end),
            Char('g') => self.pending = Pending::G,
            Char('i') => self.insert_mode(),
            Char('a') => self.append_mode(),
            Char('o') => self.open(LinePlacement::Below),
            Char('O') => self.open(LinePlacement::Above),
            Char('v') if select => self.mode = Mode::Normal,
            Char('v') => self.select_mode(),
            Char('d') => self.delete_selection(SelectionEdit::Delete),
            Char('c') => self.delete_selection(SelectionEdit::Change),
            Char('y') => {
                if key.kind != KeyEventKind::Press {
                    return Outcome::Handled;
                }
                let text = self.doc.slice(..);
                let s: Vec<String> = self
                    .sel
                    .iter()
                    .map(|r| {
                        let mut fragment = self.clip(*r).fragment(text).into_owned();
                        // The private terminator represents a final LF for
                        // Helix-style linewise yanks, never a literal user CR.
                        if r.to() == text.len_chars() {
                            fragment.push('\n');
                        }
                        fragment
                    })
                    .collect();
                self.exit_select();
                return Outcome::Yank(s.join("\n"));
            }
            Char('r') => self.pending = Pending::Replace,
            Char('x') => self.extend_line_below(),
            Char('>') => self.indent(IndentAction::Indent),
            Char('<') => self.indent(IndentAction::Unindent),
            Char('s') => {
                self.pending = Pending::Prompt {
                    buf: String::new(),
                    selection: self.sel.clone(),
                }
            }
            Char('*') => self.search_selection(),
            Char('n') => self.search(Direction::Forward),
            Char('N') => self.search(Direction::Backward),
            // Demi: `/` starts a slash command in the input box.
            Char('/') => {
                self.exit_select();
                self.insert_mode();
                self.insert_str("/");
            }
            Char('u') => self.undo_redo(HistoryAction::Undo),
            Char('U') => self.undo_redo(HistoryAction::Redo),
            Char('C') => self.copy_selection_down(),
            Char('%') => {
                let end = self.doc.len_chars();
                self.set_sel(Selection::single(0, end));
            }
            Char(';') => self.transform(|text, r| {
                let p = r.cursor(text);
                Range::new(p, p)
            }),
            Char(',') => {
                let p = self.sel.primary();
                self.set_sel(Selection::single(p.anchor, p.head));
            }
            Char('m') => self.pending = Pending::Match,
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }
}
