//! TUI-local safety for ordinary chat Send. The detached receipt lane is
//! independent of the feed; reconnecting, scrolling or dismissing an Issue
//! neither resends a draft nor resolves a missing receipt.

use super::desk::DraftScope;
use super::feedback_layout::PaneFeedback;
use super::message::{RecoveryOrigin, Severity};
use super::{App, Focus, Submission, take_rows};
use super::{board::safe_inline, surface};
use crate::worker::Work;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use demi_protocol::agent::{Lifecycle, RunStatus};
use demi_protocol::daemon::SendMode;
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Outbox {
    unconfirmed: Vec<Unconfirmed>,
    review: Option<Review>,
}

struct Unconfirmed {
    submission: Submission,
    generation: u32,
    recipient: String,
    error: String,
    rearmed: bool,
}

struct Review {
    kind: ReviewKind,
    visit: u64,
    scroll: usize,
    max_scroll: usize,
    painted_accept: bool,
    stale: bool,
}

enum ReviewKind {
    Unconfirmed { index: usize, revision: u64 },
    Held(Box<Submission>, HeldWitness),
}

/// Rows expose a held count, not message IDs/text. Never pass off the
/// separate native/compaction queue previews as the held messages.
#[derive(PartialEq, Eq, Clone)]
pub(super) struct HeldWitness {
    count: u32,
    lifecycle: Lifecycle,
    status: RunStatus,
    visit: u64,
}

impl Outbox {
    pub(super) fn review_open(&self) -> bool {
        self.review.is_some()
    }

    fn invalidate_conversation_review(&mut self, id: &AgentId) {
        if let Some(review) = &mut self.review
            && match &review.kind {
                ReviewKind::Unconfirmed { index, .. } => {
                    &self.unconfirmed[*index].submission.id == id
                }
                ReviewKind::Held(send, _) => &send.id == id,
            }
        {
            // Keep ownership until Esc: a pending review key must not
            // fall through as an edit of the guarded draft.
            review.stale = true;
            review.painted_accept = false;
        }
    }

    pub(super) fn invalidate_paint(&mut self) {
        if let Some(review) = &mut self.review {
            review.painted_accept = false;
        }
    }
}

impl App {
    pub(super) fn invalidate_outbox_review(&mut self, id: &AgentId) {
        self.outbox.invalidate_conversation_review(id);
    }

    fn matching_unconfirmed_chat(&self, id: &AgentId, revision: u64, text: &str) -> Option<usize> {
        self.outbox.unconfirmed.iter().rposition(|item| {
            !item.rearmed
                && &item.submission.id == id
                && if let Some(params) = &item.submission.attachments {
                    // Edits and removing refs neither settle an uncertain
                    // Send nor automatically re-arm this exact draft.
                    self.has_attachment_draft_identity(&params.params.draft)
                } else {
                    item.submission.text == text
                        // History can recall a catalogued command with a new
                        // revision. Exact repetitions still need explicit re-arm.
                        && (item.submission.revision == revision || item.submission.catalogued_prompt)
                }
        })
    }

    fn current_unconfirmed_chat(&self) -> Option<usize> {
        let DraftScope::Chat(id) = self.current_prompt_scope()? else {
            return None;
        };
        if self.selected.as_ref() != Some(&id) {
            return None;
        }
        self.matching_unconfirmed_chat(&id, self.editor_revision, &self.editor.text())
    }

    pub(super) fn exit_catalogued_send_checks(&self) -> Vec<(AgentId, u64)> {
        // Ordinary sends only guard their draft revision. A catalogued
        // prompt still guards an exact match after a history recall.
        self.outbox
            .unconfirmed
            .iter()
            .filter(|item| {
                !item.rearmed
                    && item.submission.catalogued_prompt
                    && self.agents.iter().any(|row| row.id == item.submission.id)
            })
            .map(|item| (item.submission.id.clone(), item.submission.revision))
            .collect()
    }

    pub(super) fn attachment_check_exists(&self, id: &AgentId) -> bool {
        self.outbox.unconfirmed.iter().any(|item| {
            !item.rearmed
                && &item.submission.id == id
                && item
                    .submission
                    .attachments
                    .as_ref()
                    .is_some_and(|bundle| self.has_attachment_draft_identity(&bundle.params.draft))
        })
    }

    pub(super) fn block_attachment_check(&mut self, id: &AgentId) -> bool {
        if !self.attachment_check_exists(id) {
            return false;
        }
        if !(self.composer_owns_input() && self.inspect_unconfirmed_chat()) {
            self.notice(
                Severity::Warning,
                "Attachment send unconfirmed; inspect the original chat draft",
            );
        }
        true
    }

    pub(super) fn attachment_exit_checks(&self) -> Vec<(AgentId, u64)> {
        self.outbox
            .unconfirmed
            .iter()
            .filter(|item| !item.rearmed && item.submission.attachments.is_some())
            .map(|item| (item.submission.id.clone(), item.submission.revision))
            .collect()
    }

    pub(super) fn chat_draft_is_unconfirmed(&self) -> bool {
        self.current_unconfirmed_chat().is_some()
    }

    pub(super) fn chat_send_unconfirmed(
        &mut self,
        submission: Submission,
        generation: u32,
        name: String,
        error: String,
    ) {
        self.recovery(
            RecoveryOrigin::Send(submission.id.clone()),
            Severity::Error,
            format!("Send to {name} not confirmed"),
            format!(
                "Send to {name} ({}) was not confirmed: {error}. It may have arrived. Reconnect and check the original transcript and queue before sending again. If the conversation was reset, check its archive. Demi did not retry. The unchanged draft opens the outbox review with Enter.\n\nOriginal conversation generation: {generation}.",
                submission.id,
            ),
        );
        self.outbox.unconfirmed.push(Unconfirmed {
            submission,
            generation,
            recipient: name,
            error,
            rearmed: false,
        });
    }

    pub(super) fn outbox_composer_hint(&self, feedback: &mut PaneFeedback) {
        if self.chat_draft_is_unconfirmed() && feedback.input.is_none() {
            let hint = if self.editor.text().trim() == "/new"
                && self
                    .editor_agent
                    .as_ref()
                    .is_some_and(|id| self.fresh_offered(id))
            {
                "Send unconfirmed · /new will not retry"
            } else {
                "Send unconfirmed · Enter inspects"
            };
            feedback.input = Some(Line::styled(hint, theme::ATTENTION));
        }
    }

    fn open_outbox_review(&mut self, kind: ReviewKind) {
        self.transcript_drag = None;
        self.outbox.review = Some(Review {
            kind,
            visit: self.chat.visit,
            scroll: 0,
            max_scroll: 0,
            painted_accept: false,
            stale: false,
        });
        self.dirty = true;
    }

    pub(super) fn inspect_unconfirmed_chat(&mut self) -> bool {
        let Some(index) = self.current_unconfirmed_chat() else {
            return false;
        };
        self.open_outbox_review(ReviewKind::Unconfirmed {
            index,
            revision: self.editor_revision,
        });
        true
    }

    pub(super) fn block_unconfirmed_submission(&mut self, send: &Submission) -> bool {
        if send.topic.is_some()
            || self
                .matching_unconfirmed_chat(&send.id, send.revision, &send.text)
                .is_none()
        {
            return false;
        }
        if self.composer_owns_input() && self.chat_draft_matches(send) {
            self.inspect_unconfirmed_chat();
        } else {
            self.notice(
                Severity::Warning,
                "Send unconfirmed; inspect the original chat draft",
            );
        }
        true
    }

    fn chat_draft_matches(&self, send: &Submission) -> bool {
        self.focus == Focus::Input
            && self.selected.as_ref() == Some(&send.id)
            && matches!(self.current_prompt_scope(), Some(DraftScope::Chat(id)) if id == send.id)
            && self.editor_revision == send.revision
            && self.editor.text() == send.text
    }

    fn chat_feed_current(&self) -> bool {
        self.link.feed.is_some() && self.telemetry_current()
    }

    fn held_witness(&self) -> Option<HeldWitness> {
        let row = self
            .chat_feed_current()
            .then(|| self.selected_telemetry())
            .flatten()?;
        (row.held > 0).then(|| HeldWitness {
            count: row.held,
            lifecycle: row.lifecycle.clone(),
            status: row.status,
            visit: self.chat.visit,
        })
    }

    fn reports_held(&self, id: &AgentId) -> bool {
        self.agents.iter().any(|row| &row.id == id && row.held > 0)
    }

    fn held_review_current(&self, send: &Submission, before: &HeldWitness) -> bool {
        self.chat_draft_matches(send)
            && self.held_witness().as_ref() == Some(before)
            && self.direct_valid_send_fence(send)
    }

    /// Keep unresolved sends and held review ahead of ordinary queue admission,
    /// including catalogued slash prompts.
    pub(super) fn review_chat_send(&mut self, send: &Submission) -> bool {
        if self.block_unconfirmed_submission(send) {
            return false;
        }
        if send.attachments.is_some() {
            // Attachment admission always refuses held input; there is no
            // reviewed override for sending this draft with held input.
            return true;
        }
        if let Some(before) = &send.held_review {
            if !self.held_review_current(send, before) {
                self.notice(
                    Severity::Warning,
                    "Held state or draft changed; review again",
                );
                return false;
            }
        } else if self.reports_held(&send.id) {
            if self.composer_owns_input()
                && self.chat_draft_matches(send)
                && let Some(before) = self.held_witness()
            {
                self.open_outbox_review(ReviewKind::Held(Box::new(send.clone()), before));
            } else {
                self.notice(Severity::Warning, "Held input may be released; reopen the original chat and review when connected");
            }
            return false;
        }
        true
    }

    pub(super) fn chat_send_dispatch_block(
        &self,
        send: &Submission,
        caught_up: bool,
    ) -> Option<&'static str> {
        // A drained mailbox is not proof of current Rows: it can be empty
        // because the subscription is absent, or a snapshot has not landed.
        // The separate Send connection can still reach the daemon in that case.
        if !self.chat_feed_current() {
            return Some("Chat updates unavailable; wait for fresh chat state");
        }
        if !caught_up {
            return Some("Chat updates are still arriving; draft kept");
        }
        let Some(row) = self.agent_telemetry(&send.id) else {
            return Some("Recipient no longer confirmed; draft kept");
        };
        if let Some(before) = &send.held_review {
            if !self.held_review_current(send, before) {
                return Some("Held state or draft changed; review again");
            }
        } else if row.held > 0 {
            return Some("Held input appeared; press Enter to review before sending");
        }
        None
    }

    pub(super) fn chat_send_not_attempted(&mut self, send: &Submission, reason: &str) {
        self.clear_mutation_progress();
        let name = self.agent_name(&send.id);
        self.send_failure_notice(
            &send.id,
            Severity::Error,
            format!("Send to {name} not attempted: {reason}"),
        );
    }

    fn outbox_review_current(&self, review: &Review) -> bool {
        !review.stale
            && review.visit == self.chat.visit
            && match &review.kind {
                ReviewKind::Unconfirmed { index, revision } => {
                    self.focus == Focus::Input
                        && self.editor_revision == *revision
                        && self.current_unconfirmed_chat() == Some(*index)
                }
                ReviewKind::Held(send, before) => self.held_review_current(send, before),
            }
    }

    fn outbox_can_accept(&self, review: &Review) -> bool {
        self.outbox_review_current(review)
            && self.chat_feed_current()
            && self
                .selected_telemetry()
                .is_some_and(|row| self.conversation_row_current(&row.id))
            && !self.mutation_pending()
    }

    /// A held release review is invalid once its displayed scope/state drifts;
    /// a later same-count snapshot must not re-enable that review.
    pub(super) fn observe_outbox_review(&mut self) {
        if let Some(review) = &self.outbox.review
            && !self.outbox_review_current(review)
            && !review.stale
        {
            self.outbox.review.as_mut().unwrap().stale = true;
            self.dirty = true;
        }
    }

    pub(super) fn outbox_key(&mut self, key: KeyEvent) {
        if !key.modifiers.is_empty() || key.kind == KeyEventKind::Release {
            return;
        }
        if matches!(key.code, KeyCode::Char('r' | 's'))
            && key.kind == KeyEventKind::Press
            && !self.drain_feed()
        {
            return;
        }
        self.sync_editor_agent();
        self.observe_outbox_review();
        let Some(review) = self.outbox.review.as_ref() else {
            return;
        };
        match key.code {
            KeyCode::Esc if key.kind == KeyEventKind::Press => {
                self.outbox.review = None;
            }
            KeyCode::Char('r' | 's')
                if key.kind == KeyEventKind::Press
                    && review.painted_accept
                    && self.outbox_can_accept(review)
                    && match review.kind {
                        ReviewKind::Unconfirmed { .. } => key.code == KeyCode::Char('r'),
                        ReviewKind::Held(_, _) => key.code == KeyCode::Char('s'),
                    } =>
            {
                match self.outbox.review.take().unwrap().kind {
                    ReviewKind::Unconfirmed { index, .. } => {
                        self.outbox.unconfirmed[index].rearmed = true;
                        self.notice(
                            Severity::Warning,
                            "Draft re-armed · Enter sends; it may duplicate the first send",
                        );
                    }
                    ReviewKind::Held(mut send, before) => {
                        send.held_review = Some(before);
                        self.queue(Work::Send(*send));
                    }
                }
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                let review = self.outbox.review.as_mut().unwrap();
                review.scroll = match key.code {
                    KeyCode::Up => review.scroll.saturating_sub(1),
                    KeyCode::PageUp => review.scroll.saturating_sub(8),
                    KeyCode::Down => review.scroll.saturating_add(1),
                    KeyCode::PageDown => review.scroll.saturating_add(8),
                    KeyCode::Home => 0,
                    _ => review.max_scroll,
                }
                .min(review.max_scroll);
            }
            _ => return,
        }
        self.dirty = true;
    }

    pub(super) fn draw_outbox_review(&mut self, frame: &mut Frame<'_>, area: Rect) -> bool {
        self.observe_outbox_review();
        let Some(review) = self.outbox.review.as_ref() else {
            return false;
        };
        let (title, recipient, send, warning, explanation, action, error) = match &review.kind {
            ReviewKind::Unconfirmed { index, .. } => {
                let item = &self.outbox.unconfirmed[*index];
                let older = item.generation < self.conversation_generation(&item.submission.id);
                (
                    "Send unconfirmed",
                    item.recipient.clone(),
                    &item.submission,
                    if older {
                        "Earlier conversation · retry may duplicate."
                    } else {
                        "Re-arm: no send; retry may duplicate."
                    }
                    .into(),
                    if older {
                        "No confirmed receipt. Check the archived session before re-arming. Re-arm does not send; a separate Enter sends to the current conversation."
                    } else {
                        "No confirmed receipt. It may have arrived. Reconnect and check the original chat and queue before retrying."
                    },
                    ("r", "re-arm"),
                    Some(item.error.as_str()),
                )
            }
            ReviewKind::Held(send, before) => (
                "Send with held input",
                self.agent_name(&send.id),
                send.as_ref(),
                format!(
                    "Send can release {} held {} before this draft.",
                    before.count,
                    if before.count == 1 {
                        "message"
                    } else {
                        "messages"
                    }
                ),
                "Held means unsent, not Pi's native queue. Only the held count is known here.\n\nFor a separate resume review, use Space a r in chat.",
                ("s", "send with held"),
                None,
            ),
        };
        let to = super::chat_identity::shorten_name(
            &safe_inline(&recipient),
            usize::from(area.width).saturating_sub(11),
        );
        let address = Line::from(vec![
            surface::literal("To ", theme::ACCENT.bold()),
            surface::literal(&to, theme::OWNER),
            surface::literal(" · Chat", theme::MUTED),
        ]);
        let mut inner = surface::sheet_with_deck(
            frame,
            area,
            surface::title(title, theme::ACCENT),
            Some(address),
        );
        let width = usize::from(inner.width);
        let controls = surface::actions(&[
            (action.0, action.1, theme::ACCENT),
            ("Esc", "back", theme::MUTED),
        ]);
        let mut identity = surface::field("Recipient ID", &send.id.0);
        let mode = surface::field(
            "Mode",
            match send.mode {
                SendMode::Auto => "Send (auto)",
                SendMode::Steer => "Steer",
                SendMode::FollowUp => "Follow-up",
            },
        );
        let mut scope = if width >= 54 && identity.width() + 5 + mode.width() <= width {
            identity.spans.push(surface::literal("  ·  ", theme::MUTED));
            identity.spans.extend(mode.spans);
            vec![identity]
        } else {
            vec![identity, mode]
        };
        scope.push(Line::styled(warning, surface::CONSEQUENCE));
        let scope = surface::rows(scope, inner.width);
        // Never let a scrollable draft or transport log displace the details that
        // authorize the action. Reserve at least a payload row, hint and controls.
        let scope_fits = scope.len() + 3 <= usize::from(inner.height);
        // Preserve the old minimum pane width after dropping the border.
        let can_accept = width >= 29
            && controls.width() <= width
            && inner.height >= 10
            && scope_fits
            && self.outbox_can_accept(review);
        let footer = if can_accept {
            controls
        } else if review.stale {
            Line::styled("State changed · Esc back", surface::CONSEQUENCE)
        } else if !self.chat_feed_current() {
            Line::styled("Reconnect first · Esc back", surface::CONSEQUENCE)
        } else {
            surface::action("Esc", "back · not ready", theme::MUTED)
        };
        if !scope_fits {
            surface::draw_row(
                frame,
                take_rows(&mut inner, 1),
                Line::styled("Resize or Esc to cancel", surface::CONSEQUENCE),
            );
            self.outbox.review.as_mut().unwrap().painted_accept = false;
            return true;
        }
        let scope_area = take_rows(&mut inner, scope.len() as u16);
        frame.render_widget(Paragraph::new(scope), scope_area);
        let mut body: Vec<_> = surface::body(explanation, Default::default()).collect();
        body.push(Line::default());
        body.push(surface::title(
            if matches!(&review.kind, ReviewKind::Held(_, _)) {
                "Current draft"
            } else {
                "Original submission"
            },
            theme::ACCENT,
        ));
        if let Some(bundle) = &send.attachments {
            let count = bundle.params.attachments.len();
            let noun = if count == 1 { "file" } else { "files" };
            body.push(Line::raw(format!("{count} {noun} attached")));
        }
        body.extend(surface::body(&send.text, Default::default()));
        if let Some(error) = error {
            body.push(surface::title("Transport evidence", theme::ACCENT));
            body.extend(surface::body(error, Default::default()));
        }
        let lines = surface::rows(body, inner.width);
        let height = usize::from(inner.height.saturating_sub(2));
        let max_scroll = lines.len().saturating_sub(height);
        let scroll = review.scroll.min(max_scroll);
        let content = take_rows(&mut inner, height as u16);
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .skip(scroll)
                    .take(height)
                    .collect::<Vec<_>>(),
            ),
            content,
        );
        if max_scroll > 0 && inner.height > 1 {
            let hint = take_rows(&mut inner, 1);
            surface::draw_row(
                frame,
                hint,
                surface::actions(&[
                    ("↑/↓", "scroll", theme::MUTED),
                    ("Home/End", "jump", theme::MUTED),
                ]),
            );
        }
        surface::draw_row(frame, take_rows(&mut inner, 1), footer);
        let review = self.outbox.review.as_mut().unwrap();
        review.scroll = scroll;
        review.max_scroll = max_scroll;
        review.painted_accept = can_accept;
        true
    }
}
