//! S6 spike: `demi-editor` — Helix-style modal input box on `helix-core`.
//!
//! Behavioural spec: the owner's Pi `helix-mode` extension. Cursor model follows
//! that spec: Insert/Normal hold point ranges (a bar/block at a char offset that
//! may sit on a line's newline or at EOF); Select holds helix 1-width ranges, so
//! `v`+motion selections are inclusive exactly like the Pi extension.

pub mod layout;
pub mod widget;
#[cfg(test)]
mod tests;

use helix_core::doc_formatter::TextFormat;
use helix_core::graphemes::{next_grapheme_boundary, prev_grapheme_boundary};
use helix_core::history::{History, State};
use helix_core::movement::{self, Direction, Movement};
use helix_core::text_annotations::TextAnnotations;
use helix_core::textobject::{textobject_word, TextObject};
use helix_stdx::rope::RopeSliceExt;
use helix_core::{Range, Rope, RopeSlice, Selection, SmallVec, Tendril, Transaction};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Insert,
    Normal,
    Select,
}

/// What the host should do after a key. The editor never touches the clipboard,
/// the transcript or the agent: it reports intent and the TUI acts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Key consumed (text, cursor or mode may have changed).
    Handled,
    /// Key not claimed by the editor: offer it to the TUI keymap (Pi conflict policy).
    Ignored,
    /// `enter` (Insert/Normal) or `alt+enter`: host reads `text()`, sends, then `clear()`.
    Submit(SubmitKind),
    /// `escape` in Normal mode with nothing editor-local to cancel (interrupt / clear tool row).
    Escape,
    /// `ctrl+g`: host suspends, runs `$EDITOR` on `text()`, then `set_text()`.
    ExternalEditor,
    /// `y`: host copies to the system clipboard (OSC 52 / arboard).
    Yank(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitKind {
    /// `enter`: send with the agent's default delivery (`auto`).
    Default,
    /// `alt+enter`: queue as follow-up.
    FollowUp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptKind {
    SelectRegex,
}

#[derive(Clone, Debug)]
enum Pending {
    None,
    G,
    Replace,
    Match,
    MatchObject(TextObject),
    Label { prefix: Option<char> },
    Prompt { kind: PromptKind, buf: String },
}

pub struct Editor {
    doc: Rope,
    sel: Selection,
    mode: Mode,
    pending: Pending,
    labels: Vec<(String, usize)>,
    search: Option<String>,
    history: History,
    /// Uncommitted edit group: (state before group, composed transaction).
    group: Option<(State, Transaction)>,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new("")
    }
}

fn block(text: RopeSlice, p: usize) -> Range {
    Range::new(p, next_grapheme_boundary(text, p))
}

fn is_word(c: char) -> bool {
    helix_core::chars::char_is_word(c)
}

impl Editor {
    /// New editor in Insert mode with the cursor at the end (Pi `setText`).
    pub fn new(text: &str) -> Self {
        let doc = Rope::from(text);
        let len = doc.len_chars();
        Self {
            doc,
            sel: Selection::point(len),
            mode: Mode::Insert,
            pending: Pending::None,
            labels: Vec::new(),
            search: None,
            history: History::default(),
            group: None,
        }
    }

    // ── Host API ────────────────────────────────────────────────────────────

    pub fn text(&self) -> String {
        self.doc.to_string()
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    /// Replace all text (external editor result, history recall); undoable.
    pub fn set_text(&mut self, text: &str) {
        let tx = Transaction::change(
            &self.doc,
            [(0, self.doc.len_chars(), Some(Tendril::from(text)))].into_iter(),
        );
        let len = text.chars().count();
        self.apply(tx.with_selection(Selection::point(len)));
        self.commit();
    }
    /// After a successful submit. Returns to Insert like Pi's editor.
    pub fn clear(&mut self) {
        self.set_text("");
        self.enter(Mode::Insert);
    }
    /// Mode indicator text for the border: `INSERT`, `NORMAL`, `SELECT (n)`.
    pub fn mode_label(&self) -> String {
        match self.mode {
            Mode::Insert => "INSERT".into(),
            Mode::Normal => "NORMAL".into(),
            Mode::Select => format!("SELECT ({})", self.sel.primary().len()),
        }
    }
    /// Mini-prompt contents (rendered in place of the bottom border), if open.
    pub fn prompt(&self) -> Option<(&PromptKind, &str)> {
        match &self.pending {
            Pending::Prompt { kind, buf } => Some((kind, buf.as_str())),
            _ => None,
        }
    }
    /// Active `gw` labels as (label, char offset), and the typed first char.
    pub fn labels(&self) -> Option<(&[(String, usize)], Option<char>)> {
        match self.pending {
            Pending::Label { prefix } => Some((&self.labels, prefix)),
            _ => None,
        }
    }
    pub fn selection(&self) -> &Selection {
        &self.sel
    }
    pub fn rope(&self) -> &Rope {
        &self.doc
    }
    /// Primary cursor as char offset.
    pub fn cursor_offset(&self) -> usize {
        self.cursor_of(self.sel.primary())
    }
    /// Primary cursor as logical (line, char col).
    pub fn cursor(&self) -> (usize, usize) {
        let p = self.cursor_offset();
        let line = self.doc.char_to_line(p);
        (line, p - self.doc.line_to_char(line))
    }
    /// Text of the primary selection in Select mode.
    pub fn selection_text(&self) -> Option<String> {
        (self.mode == Mode::Select).then(|| self.sel.primary().fragment(self.doc.slice(..)).into())
    }

    // ── Internals ───────────────────────────────────────────────────────────

    fn cursor_of(&self, r: Range) -> usize {
        match self.mode {
            Mode::Select => r.cursor(self.doc.slice(..)),
            _ => r.head,
        }
    }

    fn enter(&mut self, mode: Mode) {
        self.pending = Pending::None;
        if self.mode == Mode::Insert && mode != Mode::Insert {
            self.commit();
        }
        let text = self.doc.slice(..);
        self.sel = match (self.mode, mode) {
            (Mode::Select, Mode::Select) => self.sel.clone(),
            (_, Mode::Select) => self.sel.clone().transform(|r| block(text, r.head)),
            (Mode::Select, _) => self.sel.clone().transform(|r| Range::point(r.cursor(text))),
            _ => self.sel.clone(),
        };
        self.mode = mode;
    }

    fn apply(&mut self, tx: Transaction) {
        let before = State { doc: self.doc.clone(), selection: self.sel.clone() };
        let sel = tx.selection().cloned().unwrap_or_else(|| self.sel.clone().map(tx.changes()));
        tx.apply(&mut self.doc);
        self.sel = sel;
        let tx = tx.with_selection(self.sel.clone());
        self.group = Some(match self.group.take() {
            Some((st, acc)) => (st, acc.compose(tx)),
            None => (before, tx),
        });
    }

    fn commit(&mut self) {
        if let Some((state, tx)) = self.group.take() {
            self.history.commit_revision(&tx, &state);
        }
    }

    fn undo_redo(&mut self, undo: bool) {
        self.commit();
        let tx = if undo { self.history.undo() } else { self.history.redo() }.cloned();
        if let Some(tx) = tx {
            tx.apply(&mut self.doc);
            let sel = tx.selection().cloned().unwrap_or_else(|| self.sel.clone().map(tx.changes()));
            let len = self.doc.len_chars();
            let text = self.doc.slice(..);
            self.sel = sel.transform(|r| Range::point(r.cursor(text).min(len)));
            self.mode = Mode::Normal;
        }
    }

    /// Move every cursor: `target(text, cursor) -> new cursor`. Extends in Select.
    fn motion(&mut self, target: impl Fn(RopeSlice, usize) -> usize) {
        let text = self.doc.slice(..);
        let select = self.mode == Mode::Select;
        self.sel = self.sel.clone().transform(|r| {
            let cur = if select { r.cursor(text) } else { r.head };
            let to = target(text, cur);
            if select {
                r.put_cursor(text, to, true)
            } else {
                Range::point(to)
            }
        });
    }

    fn vertical(&mut self, dir: Direction) {
        let text = self.doc.slice(..);
        let fmt = TextFormat::default();
        let mut ann = TextAnnotations::default();
        let select = self.mode == Mode::Select;
        let behaviour = if select { Movement::Extend } else { Movement::Move };
        self.sel = self.sel.clone().transform(|r| {
            let start = if select { r } else { block(text, r.head) };
            let moved = movement::move_vertically(text, start, dir, 1, behaviour, &fmt, &mut ann);
            if select {
                moved
            } else {
                Range::point(moved.cursor(text))
            }
        });
    }

    fn line_start(text: RopeSlice, p: usize) -> usize {
        text.line_to_char(text.char_to_line(p))
    }
    fn line_end(text: RopeSlice, p: usize) -> usize {
        let line = text.char_to_line(p);
        let l = text.line(line);
        let ending = helix_core::line_ending::get_line_ending(&l).map_or(0, |e| e.len_chars());
        text.line_to_char(line) + l.len_chars() - ending
    }

    /// Ranges an operator acts on: the selection in Select, the grapheme under each cursor otherwise.
    fn op_selection(&self) -> Selection {
        let text = self.doc.slice(..);
        match self.mode {
            Mode::Select => self.sel.clone(),
            _ => self.sel.clone().transform(|r| block(text, r.head)),
        }
    }

    fn delete(&mut self) {
        let ops = self.op_selection();
        let tx = Transaction::delete_by_selection(&self.doc, &ops, |r| (r.from(), r.to()));
        let sel = ops.transform(|r| Range::point(r.from())).map(tx.changes());
        self.apply(tx.with_selection(sel));
        self.mode = Mode::Normal;
    }

    fn insert_str(&mut self, s: &str) {
        let tx = Transaction::insert(&self.doc, &self.sel, Tendril::from(s));
        self.apply(tx);
    }

    fn open_line(&mut self, below: bool) {
        let text = self.doc.slice(..);
        let mut at: Vec<usize> = self
            .sel
            .iter()
            .map(|r| {
                let p = self.cursor_of(*r);
                if below {
                    Self::line_end(text, p)
                } else {
                    Self::line_start(text, p)
                }
            })
            .collect();
        at.sort_unstable();
        at.dedup();
        let tx = Transaction::change(&self.doc, at.iter().map(|&p| (p, p, Some(Tendril::from("\n")))));
        let assoc = if below { helix_core::Assoc::After } else { helix_core::Assoc::Before };
        let ranges: SmallVec<[Range; 1]> =
            at.iter().map(|&p| Range::point(tx.changes().map_pos(p, assoc))).collect();
        self.mode = Mode::Insert;
        self.apply(tx.with_selection(Selection::new(ranges, 0)));
    }

    fn replace_with(&mut self, ch: char) {
        let ops = self.op_selection();
        let text = self.doc.slice(..);
        let tx = Transaction::change_by_selection(&self.doc, &ops, |r| {
            let n = r.slice(text).graphemes().count();
            (r.from(), r.to(), Some(Tendril::from(ch.to_string().repeat(n))))
        });
        // Helix keeps cursors/selections on the replaced text.
        let keep = self.sel.clone().map(tx.changes());
        self.apply(tx.with_selection(keep));
    }

    fn select_line(&mut self) {
        let text = self.doc.slice(..);
        let len = text.len_chars();
        let n_lines = text.len_lines();
        let extending = self.mode == Mode::Select;
        let line_start_or_len = |l: usize| if l < n_lines { text.line_to_char(l) } else { len };
        self.sel = self.sel.clone().transform(|r| {
            let (first, last) = if extending {
                r.line_range(text)
            } else {
                let l = text.char_to_line(r.head);
                (l, l)
            };
            let start = text.line_to_char(first);
            let mut end = line_start_or_len(last + 1);
            if extending && r.from() == start && r.to() == end {
                end = line_start_or_len(last + 2);
            }
            Range::new(start, end)
        });
        self.mode = Mode::Select;
    }

    fn indent(&mut self, indent: bool) {
        let text = self.doc.slice(..);
        let mut lines: Vec<usize> = Vec::new();
        for r in self.op_selection().iter() {
            let (a, b) = r.line_range(text);
            lines.extend(a..=b);
        }
        lines.sort_unstable();
        lines.dedup();
        let changes: Vec<_> = lines
            .into_iter()
            .filter_map(|l| {
                let s = text.line_to_char(l);
                if indent {
                    Some((s, s, Some(Tendril::from("  "))))
                } else {
                    let n = text.line(l).chars().take(2).take_while(|c| *c == ' ').count();
                    (n > 0).then_some((s, s + n, None))
                }
            })
            .collect();
        let tx = Transaction::change(&self.doc, changes.into_iter());
        // Keep line-wise selections line-wise (anchor at line start stays there).
        let old = self.doc.slice(..);
        let starts: Vec<bool> = self.sel.iter().map(|r| r.from() == Self::line_start(old, r.from())).collect();
        let mapped = self.sel.clone().map(tx.changes());
        let mut new_doc = self.doc.clone();
        tx.apply(&mut new_doc);
        let nt = new_doc.slice(..);
        let mut i = 0;
        let sel = mapped.transform(|r| {
            let keep = starts[i];
            i += 1;
            if !keep || r.is_empty() {
                return r;
            }
            let from = Self::line_start(nt, r.from());
            if r.anchor < r.head { Range::new(from, r.head) } else { Range::new(r.anchor, from) }
        });
        self.apply(tx.with_selection(sel));
    }

    fn word_under_cursor(&self) -> Option<String> {
        let text = self.doc.slice(..);
        let p = self.cursor_offset();
        let r = textobject_word(text, block(text, p), TextObject::Inside, 1, false);
        (!r.is_empty()).then(|| r.fragment(text).into())
    }

    fn search_selection(&mut self) {
        let word = match self.mode {
            Mode::Select => self.selection_text(),
            _ => self.word_under_cursor(),
        };
        let Some(word) = word.filter(|w| !w.is_empty()) else { return };
        let l = if word.starts_with(is_word) { "\\b" } else { "" };
        let r = if word.ends_with(is_word) { "\\b" } else { "" };
        self.search = Some(format!("{l}{}{r}", helix_core::regex::escape(&word)));
        self.next_match(true);
    }

    fn next_match(&mut self, forward: bool) {
        let Some(pat) = self.search.clone() else { return };
        let Ok(re) = helix_core::regex::Regex::new(&pat) else { return };
        let s = self.doc.to_string();
        let ms: Vec<(usize, usize)> = re
            .find_iter(&s)
            .filter(|m| !m.is_empty())
            .map(|m| (self.doc.byte_to_char(m.start()), self.doc.byte_to_char(m.end())))
            .collect();
        if ms.is_empty() {
            return;
        }
        let cur = self.cursor_offset();
        let (a, b) = if forward {
            *ms.iter().find(|m| m.0 > cur).unwrap_or(&ms[0])
        } else {
            // Helix: search backwards from the selection start, not the cursor.
            let from = if self.mode == Mode::Select { self.sel.primary().from() } else { cur };
            *ms.iter().rev().find(|m| m.0 < from).unwrap_or(&ms[ms.len() - 1])
        };
        self.sel = Selection::single(a, b);
        self.mode = Mode::Select;
    }

    /// Helix `s`: every match inside the selection becomes a selection (multi-cursor).
    fn select_regex(&mut self, pat: &str) {
        let Ok(re) = helix_stdx::rope::Regex::new(pat) else { return };
        let scope = match self.mode {
            Mode::Select => self.sel.clone(),
            _ => Selection::single(0, self.doc.len_chars()),
        };
        if let Some(sel) = helix_core::selection::select_on_matches(self.doc.slice(..), &scope, &re) {
            self.sel = sel;
            self.mode = Mode::Select;
        }
    }

    /// Helix `C`: copy each single-line selection onto the next line (multi-cursor).
    fn copy_selection_down(&mut self) {
        let text = self.doc.slice(..);
        let mut ranges: SmallVec<[Range; 1]> = self.sel.ranges().into();
        for r in self.sel.iter() {
            let (first, last) = r.line_range(text);
            if first != last || last + 1 >= text.len_lines() {
                continue;
            }
            let start = text.line_to_char(first);
            let next = text.line_to_char(last + 1);
            let next_end = Self::line_end(text, next);
            let at = |p: usize| (next + (p - start)).min(next_end);
            ranges.push(Range::new(at(r.anchor), at(r.head)));
        }
        let primary = ranges.len() - 1;
        self.sel = Selection::new(ranges, primary);
    }

    fn label_candidates(&self) -> Vec<(String, usize)> {
        let chars: Vec<char> = self.doc.chars().collect();
        let cur = self.cursor_offset();
        let mut cands: Vec<usize> = (0..chars.len())
            .filter(|&i| {
                is_word(chars[i])
                    && (i == 0 || !is_word(chars[i - 1]))
                    && chars.get(i + 1).is_some_and(|c| is_word(*c))
            })
            .collect();
        cands.sort_by_key(|&o| (o.abs_diff(cur), o < cur));
        let alphabet: Vec<char> = ('a'..='z').collect();
        let labels = alphabet.iter().flat_map(|a| alphabet.iter().map(move |b| format!("{a}{b}")));
        cands.into_iter().zip(labels).map(|(o, l)| (l, o)).collect()
    }

    // ── Key handling ────────────────────────────────────────────────────────

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if ctrl && key.code == KeyCode::Char('g') {
            self.pending = Pending::None;
            return Outcome::ExternalEditor;
        }
        match std::mem::replace(&mut self.pending, Pending::None) {
            Pending::None => {}
            Pending::G => {
                let len = self.doc.len_chars();
                match key.code {
                    KeyCode::Char('g') => self.motion(|_, _| 0),
                    KeyCode::Char('e') => self.motion(|_, _| len),
                    KeyCode::Char('w') => {
                        self.labels = self.label_candidates();
                        if !self.labels.is_empty() {
                            self.pending = Pending::Label { prefix: None };
                        }
                    }
                    _ => {}
                }
                return Outcome::Handled;
            }
            Pending::Replace => {
                if let (KeyCode::Char(c), false) = (key.code, ctrl) {
                    self.replace_with(c);
                    self.commit();
                }
                return Outcome::Handled;
            }
            Pending::Match => {
                match key.code {
                    KeyCode::Char('i') => self.pending = Pending::MatchObject(TextObject::Inside),
                    KeyCode::Char('a') => self.pending = Pending::MatchObject(TextObject::Around),
                    _ => {}
                }
                return Outcome::Handled;
            }
            Pending::MatchObject(obj) => {
                if let KeyCode::Char(c @ ('w' | 'W')) = key.code {
                    let text = self.doc.slice(..);
                    let sel = self.op_selection();
                    self.sel = sel.transform(|r| textobject_word(text, r, obj, 1, c == 'W'));
                    self.mode = Mode::Select;
                }
                return Outcome::Handled;
            }
            Pending::Label { prefix } => {
                let KeyCode::Char(c) = key.code else { return Outcome::Handled };
                match prefix {
                    None if self.labels.iter().any(|(l, _)| l.starts_with(c)) => {
                        self.pending = Pending::Label { prefix: Some(c) };
                    }
                    None => {}
                    Some(p) => {
                        let want = format!("{p}{c}");
                        if let Some(&(_, off)) = self.labels.iter().find(|(l, _)| *l == want) {
                            self.motion(|_, _| off);
                        }
                    }
                }
                return Outcome::Handled;
            }
            Pending::Prompt { kind, mut buf } => {
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => match kind {
                        PromptKind::SelectRegex => self.select_regex(&buf),
                    },
                    KeyCode::Backspace => {
                        buf.pop();
                        self.pending = Pending::Prompt { kind, buf };
                    }
                    KeyCode::Char(c) if !ctrl => {
                        buf.push(c);
                        self.pending = Pending::Prompt { kind, buf };
                    }
                    _ => self.pending = Pending::Prompt { kind, buf },
                }
                return Outcome::Handled;
            }
        }

        if self.mode == Mode::Insert {
            return self.insert_key(key, ctrl, alt, shift);
        }
        self.normal_key(key, ctrl, alt)
    }

    fn insert_key(&mut self, key: KeyEvent, ctrl: bool, alt: bool, shift: bool) -> Outcome {
        match key.code {
            KeyCode::Esc => self.enter(Mode::Normal),
            KeyCode::Enter if alt => return Outcome::Submit(SubmitKind::FollowUp),
            KeyCode::Enter if shift => self.insert_str("\n"),
            KeyCode::Enter => return Outcome::Submit(SubmitKind::Default),
            KeyCode::Char('j') if ctrl => self.insert_str("\n"),
            KeyCode::Char(_) if ctrl || alt => return Outcome::Ignored,
            KeyCode::Char(c) => self.insert_str(c.encode_utf8(&mut [0; 4])),
            KeyCode::Tab => self.insert_str("\t"),
            KeyCode::Backspace => {
                let text = self.doc.slice(..);
                let tx = Transaction::delete_by_selection(&self.doc, &self.sel, |r| {
                    (prev_grapheme_boundary(text, r.head), r.head)
                });
                self.apply(tx);
            }
            KeyCode::Delete => {
                let text = self.doc.slice(..);
                let tx = Transaction::delete_by_selection(&self.doc, &self.sel, |r| {
                    (r.head, next_grapheme_boundary(text, r.head))
                });
                self.apply(tx);
            }
            KeyCode::Left => self.motion(prev_grapheme_boundary),
            KeyCode::Right => self.motion(next_grapheme_boundary),
            KeyCode::Up => self.vertical(Direction::Backward),
            KeyCode::Down => self.vertical(Direction::Forward),
            KeyCode::Home => self.motion(Self::line_start),
            KeyCode::End => self.motion(Self::line_end),
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }

    fn normal_key(&mut self, key: KeyEvent, ctrl: bool, alt: bool) -> Outcome {
        use KeyCode::*;
        if ctrl || alt {
            return match key.code {
                Enter if alt => Outcome::Submit(SubmitKind::FollowUp),
                _ => Outcome::Ignored,
            };
        }
        match key.code {
            Esc if self.mode == Mode::Select => self.enter(Mode::Normal),
            Esc => {
                self.sel = self.sel.clone().into_single();
                return Outcome::Escape;
            }
            Enter => return Outcome::Submit(SubmitKind::Default),
            Char('h') | Left => self.motion(prev_grapheme_boundary),
            Char('l') | Right => self.motion(next_grapheme_boundary),
            Char('j') | Down => self.vertical(Direction::Forward),
            Char('k') | Up => self.vertical(Direction::Backward),
            // Pi spec: `w` lands ON the next word start (helix-core's range head).
            Char('w') => self.motion(|t, p| movement::move_next_word_start(t, block(t, p), 1).head),
            Char('b') => self.motion(|t, p| movement::move_prev_word_start(t, block(t, p), 1).cursor(t)),
            Char('e') => self.motion(|t, p| movement::move_next_word_end(t, block(t, p), 1).cursor(t)),
            Char('0') | Home => self.motion(Self::line_start),
            Char('$') | End => self.motion(Self::line_end),
            Char('g') => self.pending = Pending::G,
            Char('i') => {
                let select = self.mode == Mode::Select;
                self.sel = self.sel.clone().transform(|r| Range::point(if select { r.from() } else { r.head }));
                self.mode = Mode::Insert;
            }
            Char('a') => {
                let text = self.doc.slice(..);
                let select = self.mode == Mode::Select;
                self.sel = self.sel.clone().transform(|r| {
                    Range::point(if select { r.to() } else { next_grapheme_boundary(text, r.head) })
                });
                self.mode = Mode::Insert;
            }
            Char('o') => self.open_line(true),
            Char('O') => self.open_line(false),
            Char('v') => {
                // Pi spec: `v` (re)anchors Select at the cursor.
                if self.mode == Mode::Select {
                    self.enter(Mode::Normal);
                }
                self.enter(Mode::Select);
            }
            Char('d') => {
                self.delete();
                self.commit();
            }
            Char('c') => {
                self.delete();
                self.mode = Mode::Insert;
            }
            Char('y') => {
                if self.mode == Mode::Select {
                    let text = self.doc.slice(..);
                    let s: Vec<String> = self.sel.fragments(text).map(|f| f.into_owned()).collect();
                    self.enter(Mode::Normal);
                    return Outcome::Yank(s.join("\n"));
                }
            }
            Char('r') => self.pending = Pending::Replace,
            Char('x') => self.select_line(),
            Char('>') | Char('<') => {
                self.indent(key.code == Char('>'));
                self.commit();
            }
            Char('s') => self.pending = Pending::Prompt { kind: PromptKind::SelectRegex, buf: String::new() },
            Char('*') => self.search_selection(),
            Char('n') => self.next_match(true),
            Char('N') => self.next_match(false),
            Char('/') => {
                self.enter(Mode::Insert);
                self.insert_str("/");
            }
            // Helix extras that helix-core makes cheap.
            Char('u') => self.undo_redo(true),
            Char('U') => self.undo_redo(false),
            Char('C') => {
                if self.mode == Mode::Normal {
                    self.enter(Mode::Select);
                }
                self.copy_selection_down();
            }
            Char('%') => {
                self.sel = Selection::single(0, self.doc.len_chars());
                self.mode = Mode::Select;
            }
            Char(';') if self.mode == Mode::Select => {
                let text = self.doc.slice(..);
                self.sel = self.sel.clone().transform(|r| block(text, r.cursor(text)));
            }
            Char(',') => self.sel = self.sel.clone().into_single(),
            Char('m') => self.pending = Pending::Match,
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }
}
