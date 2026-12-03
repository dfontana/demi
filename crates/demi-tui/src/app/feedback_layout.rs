//! Route feedback to visible controls without changing their input ownership.

#[cfg(test)]
mod tests;

use super::message::{RecoveryOrigin, Severity};
use super::{App, AttachPhase, Focus, Link, board::safe_inline};
use demi_render::{theme, wrap};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

#[derive(Default)]
pub(super) struct PaneFeedback {
    pub pane: Vec<Line<'static>>,
    pub input: Option<Line<'static>>,
    pub scoped_picker: Option<Line<'static>>,
    pub request: Vec<Line<'static>>,
    pub show_notice: bool,
}

impl PaneFeedback {
    pub(super) fn collect(app: &App, input_visible: bool, detail_visible: bool) -> Self {
        use super::sync::{ProgressDialog, ProgressOwner};

        let request = detail_visible
            .then(|| app.inbox.requests.get(app.inbox.index))
            .flatten();
        let input = input_visible.then_some(app.selected.as_ref()).flatten();
        let suggestions = input.filter(|_| {
            app.focus == Focus::Input && !app.feedback_overlay_open() && !app.panels.active()
        });
        let mut feedback = Self {
            show_notice: app.notice_visible()
                && !app.feedback_overlay_open()
                && !app.panels.active(),
            ..Self::default()
        };
        for progress in app.operation_progress() {
            let line = Line::styled(safe_inline(&progress.text), theme::ACCENT);
            match &progress.owner {
                ProgressOwner::Send(agent) if input == Some(agent) && feedback.input.is_none() => {
                    feedback.input = Some(line);
                }
                ProgressOwner::Answer(agent, id)
                    if request.is_some_and(|r| &r.agent_id == agent && &r.id == id) =>
                {
                    feedback.request.push(line);
                }
                ProgressOwner::Dialog(ProgressDialog::DirectorCreate)
                    if app.director_create.is_some() => {}
                ProgressOwner::Dialog(ProgressDialog::Remove(id))
                    if !app.message.is_open()
                        && app
                            .remove
                            .as_ref()
                            .is_some_and(|dialog| dialog.owns_pending(id)) => {}
                ProgressOwner::Dialog(ProgressDialog::ModelPicker(id))
                    if suggestions == Some(id)
                        && app
                            .popup
                            .model_picker_load
                            .as_ref()
                            .is_some_and(|load| &load.agent == id) =>
                {
                    feedback.scoped_picker = Some(line);
                }
                ProgressOwner::Dialog(ProgressDialog::ThinkingPicker(id))
                    if suggestions == Some(id)
                        && (app.popup.picker_load == Some(app.editor_revision)
                            || app.popup.submit_after_picker.as_ref().is_some_and(|draft| {
                                &draft.id == id && draft.revision == app.editor_revision
                            })) =>
                {
                    feedback.scoped_picker = Some(line);
                }
                _ => feedback.pane.push(line),
            }
        }

        // Ctrl+C targets the pane's agent, not the agent whose attach is
        // waiting. Don't advertise a shortcut blocked by an overlay or work.
        if !app.feedback_overlay_open()
            && !app.panels.active()
            && !app.mutation_pending
            && app.action.as_ref().and_then(|action| action.attach_phase())
                == Some(AttachPhase::Waiting)
            && let Some(target) = app.interrupt_target()
        {
            feedback.pane.push(Line::styled(
                format!("Ctrl+C: interrupt {}", safe_inline(&app.agent_name(target))),
                theme::MUTED,
            ));
        }

        // Entries with identical summaries can share screen space without
        // affecting how many entries are inspectable in Issue details.
        let mut seen = std::collections::HashSet::new();
        for (origin, summary) in app.recovery_reminders() {
            if !seen.insert(summary.clone()) {
                continue;
            }
            let line = Line::styled(safe_inline(&summary), theme::ATTENTION);
            match origin {
                RecoveryOrigin::Send(agent)
                    if input == Some(agent)
                        && feedback.input.is_none()
                        && feedback.scoped_picker.is_none() =>
                {
                    feedback.input = Some(line);
                }
                RecoveryOrigin::Answer(agent, id)
                    if feedback.request.is_empty()
                        && request.is_some_and(|r| &r.agent_id == agent && &r.id == id) =>
                {
                    feedback.request.push(line);
                }
                _ => feedback.pane.push(line),
            }
        }
        if let Some(line) = app.link_feedback() {
            feedback.pane.push(line);
        }
        feedback
    }

    /// Render directly under a pane title; passive notices get only spare
    /// rows, never space required for a visible question or editor.
    pub(super) fn draw_strip(
        &self,
        frame: &mut ratatui::Frame<'_>,
        content: &mut Rect,
        required: u16,
    ) -> Rect {
        let room = usize::from(content.height.saturating_sub(required));
        let width = usize::from(content.width);
        let wrapped = if width > 0
            && self.pane.len() < room
            && self.pane.iter().any(|line| line.width() > width)
        {
            self.pane
                .iter()
                .cloned()
                .flat_map(|line| wrap::wrap_line(line, width))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        // Wrap long targets only if all inline states still fit together.
        let rows = if !wrapped.is_empty() && wrapped.len() <= room {
            &wrapped
        } else {
            &self.pane
        };
        let count = rows.len().min(room);
        let show_notice = self.show_notice && width >= 8 && count < room;
        let notice = take_rows(content, u16::from(show_notice));
        let feedback = take_rows(content, count as u16);
        draw_feedback_rows(frame, feedback, rows);
        notice
    }
}

impl App {
    pub(super) fn feedback_overlay_open(&self) -> bool {
        self.help
            || self.popup.picker.is_some()
            || self.leader_deadline.is_some()
            || self.chat_header.is_open()
            || self.project_reader_open()
            || self.remove.is_some()
            || self.director_create.is_some()
            || self.quit_confirmation.is_some()
            || self.message.is_open()
    }

    fn link_feedback(&self) -> Option<Line<'static>> {
        let (text, style) = if !self.link.connected && self.link.problem.is_some() {
            ("Offline · reconnecting", theme::ATTENTION)
        } else if !self.link.connected && self.link.state != Link::Up {
            ("Connecting to demid…", theme::MUTED)
        } else if self.link.connected
            && ((self.authoritative_snapshot_received && self.link.state != Link::Up)
                || self.link.snapshot_inflight)
        {
            ("Refreshing connection…", theme::MUTED)
        } else {
            return None;
        };
        Some(Line::styled(text, style))
    }
}

pub(super) fn take_rows(area: &mut Rect, count: u16) -> Rect {
    let count = count.min(area.height);
    let taken = Rect::new(area.x, area.y, area.width, count);
    area.height -= count;
    area.y = area.y.saturating_add(count);
    taken
}

pub(super) fn draw_feedback_rows(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    rows: &[Line<'static>],
) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let visible = usize::from(area.height).min(rows.len());
    let mut lines: Vec<_> = rows[..visible]
        .iter()
        .cloned()
        .map(|line| wrap::truncate(line, width))
        .collect();
    let remaining = rows.len() - visible;
    if let Some(last) = lines.last_mut()
        && remaining > 0
    {
        // Keep the earlier operations distinct. When there isn't room for all
        // of them, show that the final row is only a partial summary.
        let suffix = Span::styled(format!(" +{remaining}"), theme::MUTED);
        if last.width() + suffix.width() <= width {
            last.spans.push(suffix);
        } else if visible > 1 && suffix.width() + 1 < width {
            *last = wrap::truncate(last.clone(), width - suffix.width());
            last.spans.push(suffix);
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

pub(super) fn form_issue(severity: Severity, text: &str) -> Line<'static> {
    let (prefix, style) = match severity {
        Severity::Info => ("", theme::MUTED),
        Severity::Warning => ("Warning: ", theme::ATTENTION),
        Severity::Error => ("Error: ", theme::ERROR),
    };
    Line::styled(format!("{prefix}{}", safe_inline(text)), style)
}
