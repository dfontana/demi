//! Owner General's local `/new` review and same-agent conversation boundary.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use demi_protocol::agent::{AgentRow, Lifecycle, Role};
use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};
use demi_protocol::conversation::{FreshParams, FreshResult};
use demi_protocol::daemon::SendMode;
use demi_protocol::ids::AgentId;
use demi_render::{theme, wrap};
use ratatui::{Frame, layout::Rect, text::Line, widgets::Paragraph};

use super::board::safe_inline;
use super::inbox::LEGACY_REVIEW_QUIET;
use super::message::{RecoveryOrigin, Severity};
use super::{
    App, Focus, InputOwner, OperationError, OperationResult, Submission, surface, take_rows,
};
use crate::worker::Work;

// A local completion only. Submit intercepts this exact name before Pi's
// catalogue (including native panels) can pick a target.
pub(super) static COMMAND: LazyLock<AgentCommand> = LazyLock::new(|| AgentCommand {
    name: "new".into(),
    source: CommandSource::Builtin,
    action: CommandAction::AttachOnly,
    description: Some("Start a fresh conversation".into()),
});

#[derive(Default)]
pub(super) struct Fresh {
    pub(super) available: bool,
    review: Option<Review>,
    // A commit receipt or a page may be newer than the subscribed row. Never
    // paint the old epoch or dispatch input while waiting for that row.
    floors: HashMap<AgentId, u32>,
}

struct Review {
    params: FreshParams,
    revision: u64,
    last_enter: Option<Instant>,
    wait_hint: bool,
    stale: bool,
    painted: bool,
}

impl Fresh {
    pub(super) fn review_open(&self) -> bool {
        self.review.is_some()
    }

    pub(super) fn clear_paint(&mut self) {
        if let Some(review) = &mut self.review {
            review.painted = false;
        }
    }
}

impl App {
    pub(super) fn fresh_offered(&self, id: &AgentId) -> bool {
        self.fresh.available
            && matches!(self.live_composer_address(), Some(super::desk::DraftScope::Chat(writer)) if &writer == id)
            && self.focus == Focus::Input
            && self.input_owner() == InputOwner::Pane
            && self.agent_telemetry(id).is_some_and(|row| {
                row.role == Role::Director && row.parent_id.is_none() && row.conversation.is_some()
            })
    }

    fn fresh_blocker(&self, id: &AgentId) -> Option<&'static str> {
        let Some(row) = self.agent_telemetry(id) else {
            return Some("Director context changed · draft kept");
        };
        if !self.telemetry_current() || !self.conversation_row_current(id) {
            Some("Director status is not current · wait for reconnect and check General")
        } else if row.held > 0 || !row.queued.is_empty() {
            Some("Held or queued input remains · fresh conversation not started")
        } else if row.open_requests > 0 || self.inbox.requests.iter().any(|r| &r.agent_id == id) {
            Some("An open request remains · fresh conversation not started")
        } else if row.lifecycle == Lifecycle::Attached {
            Some("Director is attached · fresh conversation not started")
        } else if matches!(row.lifecycle, Lifecycle::Queued | Lifecycle::Starting)
            || (row.lifecycle == Lifecycle::Running && row.status.is_starting_or_mid_turn())
            || self.compacting.contains_key(id)
        {
            Some("Director is busy · fresh conversation not started")
        } else {
            None
        }
    }

    pub(super) fn open_fresh_review(&mut self, draft: &Submission) {
        if !self.fresh_offered(&draft.id) || self.editor_agent.as_ref() != Some(&draft.id) {
            self.notice(
                Severity::Warning,
                "/new is only available in owner General · draft kept",
            );
            return;
        }
        if draft.text.trim() != "/new" || draft.mode != SendMode::Auto {
            self.notice(
                Severity::Warning,
                "Use /new with no arguments, then Enter · draft kept",
            );
            return;
        }
        if self.editor_revision != draft.revision || self.editor.text() != draft.text {
            return;
        }
        if self.mutation_pending() {
            self.pending_submission_notice();
            return;
        }
        if let Some(reason) = self.fresh_blocker(&draft.id) {
            self.notice(Severity::Warning, reason);
            return;
        }
        let Some(row) = self.agent_telemetry(&draft.id) else {
            return;
        };
        let Some(expected) = row.conversation else {
            return;
        };
        self.fresh.review = Some(Review {
            params: FreshParams {
                id: row.id.clone(),
                name: row.name.clone(),
                expected,
                // Mint only when confirmation is accepted.
                operation_id: String::new(),
            },
            revision: draft.revision,
            last_enter: Some(Instant::now()),
            wait_hint: false,
            stale: false,
            painted: false,
        });
        self.transcript_drag = None;
        self.dirty = true;
    }

    pub(super) fn fresh_context_current(&self, params: &FreshParams, revision: u64) -> bool {
        self.fresh.available
            && !self.terminal_blurred
            && self.focus == Focus::Input
            && self.selected.as_ref() == Some(&params.id)
            && self.editor_agent.as_ref() == Some(&params.id)
            && matches!(self.live_composer_address(), Some(super::desk::DraftScope::Chat(id)) if id == params.id)
            && self.editor_revision == revision
            && self.editor.text().trim() == "/new"
            && self.agent_telemetry(&params.id).is_some_and(|row| {
                row.role == Role::Director
                    && row.parent_id.is_none()
                    && row.name == params.name
                    && row.conversation == Some(params.expected)
            })
            && self.fresh_blocker(&params.id).is_none()
    }

    pub(super) fn invalidate_fresh_review(&mut self) {
        if let Some(review) = &mut self.fresh.review {
            review.stale = true;
            review.painted = false;
            self.dirty = true;
        }
        if self
            .pending
            .take_if(|work| matches!(work, Work::DirectorFresh { .. }))
            .is_some()
        {
            self.clear_mutation_progress();
            self.notice(
                Severity::Warning,
                "Director context changed · fresh conversation not started",
            );
        }
    }

    pub(super) fn observe_fresh_review(&mut self) {
        let stale_review = self.fresh.review.as_ref().is_some_and(|review| {
            !review.stale && !self.fresh_context_current(&review.params, review.revision)
        });
        let stale_submission = matches!(&self.pending, Some(Work::DirectorFresh { params, revision })
            if !self.fresh_context_current(params, *revision));
        if stale_review || stale_submission {
            self.invalidate_fresh_review();
        }
    }

    pub(super) fn fresh_key(&mut self, key: KeyEvent, now: Instant) {
        if !key.modifiers.is_empty() {
            return;
        }
        if key.code == KeyCode::Esc && key.kind == KeyEventKind::Press {
            self.fresh.review = None;
            self.dirty = true;
            return;
        }
        if key.code != KeyCode::Enter {
            return;
        }
        if key.kind == KeyEventKind::Press && !self.drain_feed() {
            self.invalidate_fresh_review();
        }
        self.observe_fresh_review();
        let Some(review) = self.fresh.review.as_mut() else {
            return;
        };
        if key.kind == KeyEventKind::Release {
            review.last_enter = None;
            review.wait_hint = false;
            self.dirty = true;
            return;
        }
        // Byte-only terminals can't distinguish held Enter from a second tap.
        // Extend the quiet interval on every raw press, and re-arm immediately
        // on a real release when the keyboard reports one.
        let held = review
            .last_enter
            .replace(now)
            .is_some_and(|last| now.saturating_duration_since(last) < LEGACY_REVIEW_QUIET);
        if held || key.kind != KeyEventKind::Press || !review.painted || review.stale {
            review.wait_hint = held || key.kind == KeyEventKind::Repeat;
            self.dirty = true;
            return;
        }
        let mut params = review.params.clone();
        let revision = review.revision;
        match crate::operation_id::new_id() {
            Ok(id) => params.operation_id = id,
            Err(error) => {
                self.fresh.review = None;
                self.notice(Severity::Error, error);
                return;
            }
        }
        let files = self.has_attachment_refs(&params.id);
        if self.queue(Work::DirectorFresh { params, revision }) {
            self.attachments.fenced_enter = files.then_some(now);
            self.fresh.review = None;
        }
    }

    pub(super) fn draw_fresh_review(&mut self, frame: &mut Frame<'_>, area: Rect) -> bool {
        self.observe_fresh_review();
        let files = self
            .fresh
            .review
            .as_ref()
            .is_some_and(|review| self.has_attachment_refs(&review.params.id));
        let Some(review) = &mut self.fresh.review else {
            return false;
        };
        let mut inner = surface::sheet(
            frame,
            area,
            surface::title("Fresh conversation", theme::ACCENT),
            true,
        );
        let width = usize::from(inner.width);
        let actions = if review.stale {
            surface::actions(&[("Esc", "cancel", theme::MUTED)])
        } else {
            surface::actions(&[
                ("Enter", "start fresh", theme::ACCENT),
                ("Esc", "cancel", theme::MUTED),
            ])
        };
        let action_height = u16::from(inner.height > 0);
        let footer = Rect::new(
            inner.x,
            inner.bottom().saturating_sub(action_height),
            inner.width,
            action_height,
        );
        inner.height = inner.height.saturating_sub(action_height);
        let body = [
            format!(
                "Start a fresh conversation with {}?",
                safe_inline(&review.params.name)
            ),
            "Your director, projects and workers stay. Previous conversation history is archived."
                .into(),
            "Shared discussion context starts fresh too. Future deliveries can still arrive."
                .into(),
        ];
        let lines: Vec<_> = body
            .into_iter()
            .chain(files.then(|| "Files stay in your draft. Nothing is sent.".into()))
            .flat_map(|line| wrap::wrap_line(Line::raw(line), width.max(1)))
            .collect();
        let complete = usize::from(inner.height) >= lines.len();
        let body_height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        super::draw_feedback_rows(frame, take_rows(&mut inner, body_height), &lines);
        let hint = if review.stale {
            Some("Director context changed · cancel and review /new again")
        } else if review.wait_hint {
            Some("Release Enter or pause, then press again")
        } else {
            None
        };
        if let Some(hint) = hint {
            frame.render_widget(
                Paragraph::new(Line::styled(hint, theme::ATTENTION))
                    .wrap(ratatui::widgets::Wrap { trim: true }),
                inner,
            );
        }
        review.painted =
            !review.stale && complete && !footer.is_empty() && actions.width() <= width;
        let actions = if !review.painted && !review.stale {
            surface::actions(&[("Esc", "cancel", theme::MUTED)])
        } else {
            actions
        };
        frame.render_widget(Paragraph::new(actions), footer);
        true
    }

    pub(super) fn fresh_done(
        &mut self,
        params: FreshParams,
        revision: u64,
        result: OperationResult<FreshResult>,
    ) {
        self.clear_mutation_progress();
        match result {
            Ok(receipt)
                if params.expected.generation.checked_add(1) == Some(receipt.generation) =>
            {
                let current = self.conversation_generation(&params.id) <= receipt.generation;
                if current {
                    self.observe_conversation_epoch(&params.id, receipt.generation);
                    // A committed rotation consumes only the reviewed /new,
                    // not a later edit or any files in this General draft.
                    self.clear_chat_revision(&params.id, revision);
                }
                if let Some(error) = receipt.startup_notice {
                    self.operation_issue(
                        RecoveryOrigin::Mutation("fresh conversation", params.id),
                        Severity::Warning,
                        format!("Fresh committed: Pi not ready · {}", params.name),
                        format!("Conversation {} committed. Previous history was archived. The fresh writer did not start cleanly: {error}", receipt.generation),
                    );
                } else if current {
                    self.notice(
                        Severity::Info,
                        format!("Fresh conversation started with {}", params.name),
                    );
                }
            }
            Ok(_) => self.fresh_unconfirmed(&params, "Unexpected conversation receipt"),
            Err(OperationError::Unconfirmed(error)) => self.fresh_unconfirmed(&params, &error),
            Err(OperationError::NotAttempted(error)) => self.notice(
                Severity::Warning,
                format!("Fresh not attempted · {}: {error}", params.name),
            ),
            Err(OperationError::Refused(error)) => self.operation_issue(
                RecoveryOrigin::Mutation("fresh conversation", params.id),
                Severity::Warning,
                format!("Fresh refused · {}", params.name),
                error,
            ),
        }
    }

    fn fresh_unconfirmed(&mut self, params: &FreshParams, error: &str) {
        self.link.lists_due = true;
        self.recovery(
            RecoveryOrigin::Mutation("fresh conversation", params.id.clone()),
            Severity::Error,
            format!("Fresh not confirmed · {}", params.name),
            format!("Operation {}: {error}. Check General for this director before trying again. Demi did not retry.", params.operation_id),
        );
    }

    pub(super) fn conversation_generation(&self, id: &AgentId) -> u32 {
        self.fresh.floors.get(id).copied().unwrap_or_default().max(
            self.agents
                .iter()
                .find(|row| &row.id == id)
                .map_or(0, row_generation),
        )
    }

    pub(super) fn conversation_row_current(&self, id: &AgentId) -> bool {
        self.fresh.floors.get(id).is_none_or(|floor| {
            self.agent_telemetry(id)
                .is_some_and(|row| row_generation(row) >= *floor)
        })
    }

    pub(super) fn observe_conversation_epoch(&mut self, id: &AgentId, generation: u32) {
        let floor = self.fresh.floors.entry(id.clone()).or_default();
        if generation <= *floor {
            return;
        }
        *floor = generation;
        if !self.conversation_row_current(id) {
            self.link.lists_due = true;
        }
        self.invalidate_conversation_caches(id);
    }
}

#[cfg(test)]
mod tests;

pub(super) fn row_generation(row: &AgentRow) -> u32 {
    row.conversation.map_or(0, |epoch| epoch.generation)
}
