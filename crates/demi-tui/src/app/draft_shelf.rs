//! Inspect the active draft and its TUI-local stash without touching the outbox.
use super::message::Severity;
use super::{App, board::safe_inline, panel::draw_chat_popup};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use demi_render::{theme, wrap::wrap_line};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
};
use unicode_width::UnicodeWidthStr;

use super::desk::DraftScope;

pub(super) struct DraftShelf {
    scope: DraftScope,
    shown: Option<(u64, DraftAction)>,
    section: usize,
    scroll: [usize; 2],
    max_scroll: [usize; 2],
    regions: [Rect; 2],
}

impl DraftShelf {
    pub(super) fn reset_review(&mut self) {
        self.shown = None;
        self.regions = [Rect::default(); 2];
    }

    fn scroll(&mut self, section: usize, delta: isize) {
        self.scroll[section] = self.scroll[section]
            .saturating_add_signed(delta)
            .min(self.max_scroll[section]);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DraftAction {
    Stash,
    Restore,
}

fn action(current: &str, stash: Option<&str>) -> Option<DraftAction> {
    match (current, stash) {
        ("", Some(_)) => Some(DraftAction::Restore),
        (_, None) if !current.trim().is_empty() => Some(DraftAction::Stash),
        _ => None,
    }
}

impl App {
    pub(super) fn open_stash_panel(&mut self) {
        if !self.popup_chat_available() {
            self.notice(Severity::Info, "Open a chat to inspect its drafts");
            return;
        }
        let Some(scope) = self.current_prompt_scope() else {
            self.notice(Severity::Info, "Select a chat first");
            return;
        };
        self.begin_chat_popup();
        self.panels.draft_shelf = Some(DraftShelf {
            scope,
            shown: None,
            section: usize::from(self.editor.text().is_empty()),
            scroll: [0; 2],
            max_scroll: [0; 2],
            regions: [Rect::default(); 2],
        });
    }

    pub(super) fn check_draft_shelf_target(&mut self) {
        if self.panels.draft_shelf.as_ref().is_some_and(|shelf| {
            !self.popup_chat_available()
                || self.current_prompt_scope().as_ref() != Some(&shelf.scope)
        }) {
            self.dismiss_panel();
        }
    }

    pub(super) fn draft_shelf_key(&mut self, key: KeyEvent) {
        self.check_draft_shelf_target();
        let Some(shelf) = self.panels.draft_shelf.as_mut() else {
            return;
        };
        if !key.modifiers.is_empty() {
            return;
        }
        self.dirty = true;
        match key.code {
            KeyCode::Esc => self.dismiss_panel(),
            KeyCode::Tab if key.kind == KeyEventKind::Press => shelf.section = 1 - shelf.section,
            KeyCode::Up | KeyCode::Down => {
                shelf.scroll(shelf.section, if key.code == KeyCode::Up { -1 } else { 1 });
            }
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                let shown = shelf.shown.take();
                let current = self.editor.text();
                let stash = self.current_prompt_stash().map(|prompt| prompt.text());
                if shown.is_some()
                    && !self.current_draft_send_pending()
                    && shown == action(&current, stash).map(|a| (self.editor_revision, a))
                {
                    self.dismiss_panel();
                    self.stash_current_prompt();
                }
            }
            _ => {}
        }
    }

    pub(super) fn draft_shelf_mouse(&mut self, wheel: Option<isize>, at: Position) -> bool {
        self.check_draft_shelf_target();
        if let Some(shelf) = &mut self.panels.draft_shelf
            && let Some(delta) = wheel
            && let Some(section) = shelf.regions.iter().position(|region| region.contains(at))
        {
            shelf.section = section;
            shelf.scroll(section, delta.signum());
            self.dirty = true;
        }
        true
    }

    pub(super) fn draw_draft_shelf(&mut self, frame: &mut Frame<'_>, input: Rect, top: u16) {
        self.check_draft_shelf_target();
        let Some(label) = self.current_prompt_scope_label() else {
            return;
        };
        let current = self.editor.text();
        let stash = self.current_prompt_stash().map(|p| p.text());
        let has_stash = stash.is_some();
        let waiting = self.current_draft_send_pending();
        let offered = if waiting {
            None
        } else {
            action(&current, stash)
        };
        let width = usize::from(input.width);
        let room = input.y.saturating_sub(top).saturating_sub(1);
        // Keep one history row above the shelf when it doesn't cost a slot.
        let height = usize::from(room - u16::from(room > 5)).min(12);
        let mut previews = [
            preview((!current.is_empty()).then_some(current.as_str()), width),
            preview(stash, width),
        ];
        let Some(shelf) = &mut self.panels.draft_shelf else {
            return;
        };
        shelf.reset_review();
        if height == 0 || width == 0 {
            return;
        }
        let title = format!("Drafts / {} ", safe_inline(&label));
        if height < 5 {
            // Keep a read-only summary on very short terminals. No invisible
            // restore/stash action even if an old frame fitted both slots.
            let text: &[_] = if height == 1 {
                &["Resize to inspect drafts"]
            } else {
                &[
                    if waiting {
                        "Current: awaiting send receipt"
                    } else if current.is_empty() {
                        "Current: empty"
                    } else {
                        "Current: draft"
                    },
                    if has_stash {
                        "Stash: saved in this TUI"
                    } else {
                        "Stash: empty"
                    },
                    "Resize to inspect drafts",
                ]
            };
            let lines = text.iter().take(height).map(|s| Line::raw(*s)).collect();
            draw_chat_popup(frame, input, top, &title, lines);
            return;
        }
        let control = match offered {
            Some(DraftAction::Restore) => "Enter: Restore to editor",
            Some(DraftAction::Stash) => "Enter: Stash prompt",
            None if waiting => "Awaiting send receipt",
            None if has_stash => "Empty editor first. Both kept.",
            None => "No prompt to stash",
        };
        let short_control = match offered {
            Some(DraftAction::Restore) => "Enter: Restore",
            Some(DraftAction::Stash) => "Enter: Stash",
            None if waiting => "Awaiting receipt",
            None if has_stash => "Both kept",
            None => "Nothing to stash",
        };
        let control = if control.width() <= width {
            control
        } else {
            short_control
        };
        let scroll_hint = "Tab: switch slot · ↑/↓: scroll";
        let show_scroll_hint = height >= 6
            && previews.iter().map(Vec::len).sum::<usize>() > height - 3
            && scroll_hint.width() <= width;
        let capacity = height - 3 - usize::from(show_scroll_hint);
        let first = (capacity / 2).min(previews[0].len());
        let second = (capacity - first).min(previews[1].len());
        let lengths = [(capacity - second).min(previews[0].len()), second];
        let mut lines = Vec::new();
        let mut content_y = [0; 2];
        for (i, heading) in ["Current prompt", "Stashed · this TUI only"]
            .into_iter()
            .enumerate()
        {
            let rows = lengths[i];
            shelf.max_scroll[i] = previews[i].len().saturating_sub(rows);
            shelf.scroll(i, 0);
            let scroll = shelf.scroll[i];
            let hint = format!(" · {}–{}/{}", scroll + 1, scroll + rows, previews[i].len());
            let heading = if shelf.max_scroll[i] > 0 && heading.width() + hint.width() <= width {
                format!("{heading}{hint}")
            } else {
                heading.to_owned()
            };
            let style = if shelf.section == i {
                theme::ACCENT
            } else {
                theme::MUTED
            };
            lines.push(Line::styled(heading, style));
            content_y[i] = lines.len() as u16;
            lines.extend(previews[i].drain(scroll..scroll + rows));
        }
        if show_scroll_hint {
            lines.push(Line::styled(scroll_hint, theme::MUTED));
        }
        lines.push(Line::styled(
            control,
            if offered.is_some() {
                theme::ACCENT
            } else {
                theme::MUTED
            },
        ));
        if let Some(area) = draw_chat_popup(frame, input, top, &title, lines) {
            for i in 0..2 {
                shelf.regions[i] = Rect::new(
                    area.x,
                    area.y + 1 + content_y[i],
                    area.width,
                    lengths[i] as u16,
                );
            }
            if control.width() <= width {
                shelf.shown = offered.map(|a| (self.editor_revision, a));
            }
        }
    }
}

fn preview(text: Option<&str>, width: usize) -> Vec<Line<'static>> {
    let Some(text) = text else {
        return vec![Line::styled("Empty", theme::MUTED)];
    };
    text.split('\n')
        .flat_map(|row| {
            let clean = row
                .split('\t')
                .map(safe_inline)
                .collect::<Vec<_>>()
                .join("\t");
            wrap_line(Line::raw(clean), width)
        })
        .collect()
}

#[cfg(test)]
mod tests;
