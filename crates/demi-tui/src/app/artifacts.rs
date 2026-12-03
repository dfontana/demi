use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::artifact::{ArtifactListResult, ArtifactReceipt, ArtifactStatus};
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};

use super::{
    App, Focus, NO_AGENT_SELECTED, board::safe_inline, message::Severity, scroll_into_view,
};
use crate::worker::Work;

#[derive(Default)]
pub(super) struct Artifacts {
    pub(super) creator: Option<AgentId>,
    generation: u64,
    due: bool,
    result: Option<Result<ArtifactListResult, String>>,
    index: usize,
    scroll: usize,
}

impl Artifacts {
    fn refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.due = true;
        self.result = None;
        self.index = 0;
        self.scroll = 0;
    }

    pub(super) fn take_due(&mut self) -> Option<Work> {
        if !std::mem::take(&mut self.due) {
            return None;
        }
        self.creator.clone().map(|creator| Work::ArtifactsList {
            creator,
            generation: self.generation,
        })
    }

    pub(super) fn complete(&mut self, generation: u64, result: Result<ArtifactListResult, String>) {
        if generation == self.generation {
            self.result = Some(result);
        }
    }

    fn receipts(&self) -> &[ArtifactReceipt] {
        match &self.result {
            Some(Ok(result)) if result.status != ArtifactStatus::Off => &result.receipts,
            _ => &[],
        }
    }

    fn selected_url(&self) -> Option<&str> {
        if matches!(&self.result, Some(Ok(r)) if r.status == ArtifactStatus::Ready) {
            self.receipts().get(self.index)?.url.as_deref()
        } else {
            None
        }
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        self.index = self
            .index
            .saturating_add_signed(delta)
            .min(self.receipts().len().saturating_sub(1));
    }

    fn summary(&self) -> Line<'static> {
        let text = match &self.result {
            None => "Loading artifacts…".into(),
            Some(Err(error)) => format!("Could not list artifacts: {}", safe_inline(error)),
            Some(Ok(result)) => match result.status {
                ArtifactStatus::Off => "Artifact hosting is off".into(),
                ArtifactStatus::Unavailable => "Artifact hosting is unavailable".into(),
                ArtifactStatus::Ready if result.receipts.is_empty() => {
                    "No published artifacts".into()
                }
                ArtifactStatus::Ready => format!(
                    "{}/{} · {}",
                    self.index + 1,
                    result.receipts.len(),
                    self.selected_url()
                        .map_or_else(|| "No URL available".into(), safe_inline),
                ),
            },
        };
        Line::styled(text, theme::MUTED)
    }
}

impl App {
    pub(super) fn open_artifacts(&mut self) {
        let Some(creator) = self
            .selected
            .clone()
            .filter(|id| self.agents.iter().any(|row| &row.id == id))
        else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        };
        self.transcript_drag = None;
        self.popup.picker = None;
        self.popup.picker_load = None;
        self.take_model_picker_load();
        self.artifacts.creator = Some(creator);
        self.artifacts.refresh();
        self.focus = Focus::Artifacts;
        self.dirty = true;
    }

    pub(super) fn close_artifacts(&mut self) {
        self.artifacts.creator = None;
        self.artifacts.due = false;
        self.artifacts.result = None;
        self.focus = Focus::Transcript;
        self.dirty = true;
    }

    pub(super) fn artifacts_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => self.close_artifacts(),
            (KeyCode::Char('r'), KeyModifiers::CONTROL) if key.kind == KeyEventKind::Press => {
                self.artifacts.refresh();
            }
            (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
                self.artifacts.move_selection(-1)
            }
            (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
                self.artifacts.move_selection(1)
            }
            (KeyCode::Enter | KeyCode::Char('y'), KeyModifiers::NONE)
                if key.kind == KeyEventKind::Press =>
            {
                if let Some(url) = self.artifacts.selected_url() {
                    self.yank(url.to_owned());
                } else {
                    self.notice(Severity::Warning, "No artifact URL to copy");
                }
            }
            _ => return,
        }
        self.dirty = true;
    }

    pub(super) fn draw_artifacts(&mut self, frame: &mut ratatui::Frame<'_>, body: Rect) {
        let name = self
            .artifacts
            .creator
            .as_ref()
            .map(|id| self.agent_name(id))
            .unwrap_or_default();
        let block = Block::bordered().title(format!(" Artifacts · {} ", safe_inline(&name)));
        let inner = block.inner(body);
        frame.render_widget(block, body);
        if inner.is_empty() {
            return;
        }
        let summary = Rect::new(inner.x, inner.y, inner.width, 1);
        frame.render_widget(Paragraph::new(self.artifacts.summary()), summary);
        if inner.height < 2 {
            return;
        }
        let hints = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::styled(
                "Enter copy URL · Ctrl+r refresh · Esc close",
                theme::MUTED,
            )),
            hints,
        );
        let rows = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 2);
        self.hit_rects.artifact_rows = rows;
        let state = &mut self.artifacts;
        scroll_into_view(&mut state.scroll, state.index, usize::from(rows.height));
        let lines: Vec<_> = state
            .receipts()
            .iter()
            .enumerate()
            .skip(state.scroll)
            .take(usize::from(rows.height))
            .map(|(index, receipt)| {
                let selected = state.index == index;
                let marker = if selected { ">" } else { " " };
                let text = format!(
                    "{marker} {}  [{}]",
                    safe_inline(&receipt.title),
                    safe_inline(&receipt.key)
                );
                if selected {
                    Line::styled(text, theme::ACCENT)
                } else {
                    Line::raw(text)
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), rows);
    }
}
