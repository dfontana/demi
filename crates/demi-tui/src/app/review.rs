use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

use super::{AgentId, App, Focus, HostAction, ReviewAction, ReviewNotes, centered_rect};

#[derive(Default)]
pub(super) struct ReviewUi {
    dialog: Option<Dialog>,
    staged: HashSet<(AgentId, String)>,
}

enum Dialog {
    Tip {
        lead: AgentId,
        value: String,
    },
    Notes {
        lead: AgentId,
        ids: Vec<String>,
        text: String,
        scroll: u16,
    },
}

impl ReviewUi {
    pub(super) fn visible(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        if let Some(Dialog::Tip { value, .. }) = &mut self.dialog {
            for byte in text
                .trim()
                .bytes()
                .take(41_usize.saturating_sub(value.len()))
            {
                value.push(if byte.is_ascii_hexdigit() {
                    byte.to_ascii_lowercase() as char
                } else {
                    '?'
                });
            }
        }
        self.visible()
    }
}

impl App {
    pub(super) fn open_review(&mut self, lead: AgentId) {
        if self.action.is_some() {
            self.set_status("Another terminal action is pending".into());
            return;
        }
        if self.agents.iter().any(|row| {
            row.id == lead
                && row.workspace_project_lead.as_ref() == Some(&lead)
                && row.workspace_creator.as_ref() == Some(&lead)
        }) {
            self.review.dialog = Some(Dialog::Tip {
                lead,
                value: String::new(),
            });
        } else {
            self.set_status("Select the original managed project lead".into());
        }
    }

    pub(super) fn show_review_notes(&mut self, notes: ReviewNotes) {
        let ReviewNotes {
            lead,
            base,
            tip,
            notes,
        } = notes;
        let (ids, comments): (Vec<_>, Vec<_>) = notes
            .into_iter()
            .filter(|(id, _)| !self.review.staged.contains(&(lead.clone(), id.clone())))
            .unzip();
        if ids.is_empty() {
            self.set_status("No new saved review notes to stage".into());
            return;
        }
        self.review.dialog = Some(Dialog::Notes {
            lead,
            ids,
            scroll: 0,
            text: format!(
                "Review feedback from tuicr session opened for JJ {base}..{tip}\n\nLine locations are viewer-relative; tuicr does not export the commit subset for each note. Verify the anchors before editing.\n\n{}",
                comments.join("\n\n")
            ),
        });
    }

    pub(super) fn review_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return None;
        }
        if key.code == KeyCode::Esc {
            self.review.dialog = None;
            return None;
        }
        match self.review.dialog.as_mut()? {
            Dialog::Tip { lead, value } => match key.code {
                KeyCode::Char(ch) if ch.is_ascii_hexdigit() && value.len() < 41 => {
                    value.push(ch.to_ascii_lowercase())
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Enter if key.kind == KeyEventKind::Press => {
                    if !value.is_empty()
                        && (value.len() != 40 || !value.bytes().all(|b| b.is_ascii_hexdigit()))
                    {
                        self.set_status("Enter a full 40-character JJ commit ID".into());
                        return None;
                    }
                    let action = HostAction::Review(
                        lead.clone(),
                        ReviewAction::Open {
                            tip: (!value.is_empty()).then(|| value.to_ascii_lowercase()),
                        },
                    );
                    self.review.dialog = None;
                    return Some(action);
                }
                _ => {}
            },
            Dialog::Notes {
                lead,
                ids,
                text,
                scroll,
            } => {
                match key.code {
                    KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down => *scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                    KeyCode::PageDown => *scroll = scroll.saturating_add(10),
                    KeyCode::Char('a') if key.kind == KeyEventKind::Press => {
                        if self.selected.as_ref() != Some(lead)
                            || !self.agents.iter().any(|row| &row.id == lead)
                        {
                            self.set_status(
                                "Original review lead is not selected; nothing staged".into(),
                            );
                        } else if !self.editor.text().is_empty() || self.mutation_pending {
                            self.set_status(
                                "Chat draft retained; clear or send it before staging review notes"
                                    .into(),
                            );
                        } else {
                            self.review
                                .staged
                                .extend(ids.iter().map(|id| (lead.clone(), id.clone())));
                            self.editor.set_text(text);
                            self.editor_revision += 1;
                            self.focus = Focus::Input;
                            self.review.dialog = None;
                            self.set_status("Review notes staged for this lead; send as an ordinary owner message".into());
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }

    pub(super) fn draw_review(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(dialog) = &self.review.dialog else {
            return;
        };
        let (title, text, scroll, height) = match dialog {
            Dialog::Tip { lead, value } => (
                format!(" External review: {} ", self.agent_name(lead)),
                format!(
                    "Paste the handoff's full tip commit ID, then Enter.\nEmpty Enter resumes the live viewer. Esc cancels.\n\nTip: {value}\n\nThe viewer's native JJ commands may snapshot the lead's working copy."
                ),
                0,
                55,
            ),
            Dialog::Notes {
                lead, text, scroll, ..
            } => (
                format!(
                    " Review notes for {} · a stages · Esc cancels ",
                    self.agent_name(lead)
                ),
                text.clone(),
                *scroll,
                85,
            ),
        };
        let modal = centered_rect(93, height, area);
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(text)
                .block(Block::bordered().title(title))
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            modal,
        );
    }
}
