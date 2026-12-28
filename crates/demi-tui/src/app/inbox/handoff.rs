//! A handoff is a settled result, not a harness request. Requests keep their
//! native indices and forms; the owner-only lead rows follow them in Inbox.
use super::*;
use crate::app::OperationResult;
use crate::worker::ReceiptId;
use demi_protocol::agent::{Lifecycle, RunStatus};
use demi_protocol::authority::ProjectHandler;
use demi_protocol::daemon::Disposition;
use demi_protocol::ids::DeliveryId;
use demi_protocol::project::{BlockedHandoff, HandoffReplyParams, HandoffTarget};

#[derive(Default)]
pub(in crate::app) struct Handoffs {
    pub(super) selected: Option<BlockedHandoff>,
    mode: Mode,
    painted: bool,
    // The selected reply uses Inbox's editor, never a chat composer. Park
    // other drafts by the entire reviewed target, including handler epoch.
    drafts: Vec<(BlockedHandoff, Editor)>,
    wait: Option<Wait>,
    uncertain: HashSet<DeliveryId>,
    retired: HashSet<DeliveryId>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Review,
    Reply,
    Dismiss,
    Changed,
}

struct Wait {
    key: ReceiptId,
    target: HandoffTarget,
    reply: bool,
}

impl App {
    pub(super) fn inbox_handoffs(&self) -> impl Iterator<Item = &BlockedHandoff> {
        self.agents.iter().filter_map(|row| {
            row.blocked_handoff.as_ref().filter(|h| {
                h.target.authority.lead_id == row.id
                    && !self.inbox.handoffs.retired.contains(&h.target.delivery_id)
            })
        })
    }

    pub(in crate::app) fn inbox_count(&self) -> usize {
        self.inbox.requests.len() + self.inbox_handoffs().count()
    }

    pub(in crate::app) fn has_blocked_handoff(&self, id: &AgentId) -> bool {
        self.inbox_handoffs()
            .any(|h| &h.target.authority.lead_id == id)
    }

    pub(in crate::app) fn handoff_detail_open(&self) -> bool {
        self.inbox.detail_open
            && self.inbox.forms.ended.is_none()
            && self.inbox.handoffs.selected.is_some()
    }

    pub(super) fn editing_handoff(&self) -> bool {
        self.handoff_detail_open() && self.inbox.handoffs.mode == Mode::Reply
    }

    pub(in crate::app) fn clear_handoff_paint(&mut self) {
        self.inbox.handoffs.painted = false;
    }

    pub(super) fn reset_handoff_review(&mut self) {
        self.inbox.handoffs.mode = Mode::Review;
        self.inbox.handoffs.painted = false;
    }

    pub(in crate::app) fn invalidate_handoff_review(&mut self) {
        if self.handoff_detail_open() {
            self.inbox.handoffs.mode = Mode::Changed;
            self.inbox.handoffs.painted = false;
        }
        if matches!(
            self.pending,
            Some(Work::ReplyHandoff(_) | Work::DismissHandoff(_))
        ) {
            self.pending = None;
            self.clear_mutation_progress();
            self.notice(
                Severity::Warning,
                "Connection changed · handoff action not attempted",
            );
        }
    }

    pub(in crate::app) fn clamp_handoffs(&mut self) {
        let Some(selected) = &self.inbox.handoffs.selected else {
            if self.inbox.requests.is_empty() && self.inbox.awaiting_custom_step.is_none() {
                self.select_inbox_request(0);
            }
            return;
        };
        let position = self.inbox_handoffs().position(|h| h == selected);
        if let Some(i) = position {
            self.inbox.index = self.inbox.requests.len() + i;
        } else if self.handoff_detail_open() {
            // Never retarget keys typed in a disappearing reply editor to
            // either another handoff or a native form (including Ctrl+x).
            self.inbox.index = self.inbox_count();
            self.inbox.handoffs.mode = Mode::Changed;
            self.inbox.handoffs.painted = false;
        } else {
            self.select_inbox_request(0);
        }
    }

    pub(super) fn park_handoff(&mut self) {
        self.reset_handoff_review();
        if let Some(handoff) = self.inbox.handoffs.selected.take()
            && !self.inbox.editor.text().is_empty()
        {
            let mut draft = std::mem::take(&mut self.inbox.editor);
            draft.finish_edit();
            self.inbox.handoffs.drafts.push((handoff, draft));
        }
    }

    pub(super) fn restore_handoff(&mut self, handoff: BlockedHandoff) {
        let drafts = &mut self.inbox.handoffs.drafts;
        if let Some(i) = drafts.iter().position(|(h, _)| h.target == handoff.target) {
            self.inbox.editor = drafts.remove(i).1;
        }
        self.inbox.handoffs.selected = Some(handoff);
    }

    pub(super) fn exit_handoff_drafts(&self, work: &mut Vec<(String, String)>) {
        let label = |h: &BlockedHandoff| {
            let target = &h.target;
            let lead = self.agent_label(&target.authority.lead_id, 18);
            (
                format!(
                    "handoff:{}:{}",
                    target.delivery_id, target.authority.revision
                ),
                format!("{lead} · reply to turn {}", target.turn),
            )
        };
        work.extend(self.inbox.handoffs.drafts.iter().map(|(h, _)| label(h)));
        if let Some(h) = &self.inbox.handoffs.selected
            && !self.inbox.editor.text().is_empty()
        {
            work.push(label(h));
        }
    }

    fn saved_handoff(&self) -> Option<&BlockedHandoff> {
        self.inbox.handoffs.drafts.iter().map(|(h, _)| h).find(|h| {
            !self
                .inbox_handoffs()
                .any(|current| current.target == h.target)
        })
    }

    pub(super) fn saved_handoff_available(&self) -> bool {
        self.saved_handoff().is_some()
    }

    pub(super) fn open_saved_handoff(&mut self) {
        if let Some(handoff) = self.saved_handoff().cloned() {
            self.select_inbox_item(self.inbox_count(), Some(handoff));
            self.inbox.handoffs.mode = Mode::Changed;
            self.inbox.detail_open = true;
        }
    }

    fn current_handoff(&self, target: &HandoffTarget) -> Option<&BlockedHandoff> {
        if !self.telemetry_current()
            || self
                .direct_ready_authority(&target.authority.lead_id)
                .as_ref()
                != Some(&target.authority)
        {
            return None;
        }
        self.inbox_handoffs().find(|h| &h.target == target)
    }

    fn handoff_reply_block(&self, h: &BlockedHandoff) -> Option<&'static str> {
        if h.private && h.target.authority.handler == ProjectHandler::Director {
            return Some("Private result. Open lead and Take over (Space p h) before replying.");
        }
        let row = self.agent_telemetry(&h.target.authority.lead_id)?;
        if row.held != 0 || row.held_recovery.is_some() {
            return Some("Check held input before replying.");
        }
        if row.lifecycle == Lifecycle::Queued || !row.queued.is_empty() {
            return Some("Input queued · check lead for progress.");
        }
        if !(matches!(row.lifecycle, Lifecycle::Parked { .. })
            || row.lifecycle == Lifecycle::Running && row.status == RunStatus::Idle)
        {
            return Some("Lead not ready · open lead to check.");
        }
        None
    }

    pub(in crate::app) fn handoff_pending(&self) -> bool {
        self.inbox.handoffs.wait.is_some()
    }

    pub(in crate::app) fn begin_handoff(
        &mut self,
        target: &HandoffTarget,
        reply: bool,
    ) -> Option<ReceiptId> {
        // This may have waited behind a read. Re-check before starting a
        // one-shot transport; the daemon validates the same exact target.
        if !self.drain_feed()
            || !self
                .current_handoff(target)
                .is_some_and(|h| !reply || self.handoff_reply_block(h).is_none())
        {
            self.clear_mutation_progress();
            self.notice(Severity::Warning, "Handoff changed · action not attempted");
            return None;
        }
        let key = self.receipt_key();
        self.inbox.handoffs.wait = Some(Wait {
            key,
            target: target.clone(),
            reply,
        });
        Some(key)
    }

    pub(in crate::app) fn handoff_done(
        &mut self,
        key: ReceiptId,
        result: OperationResult<Option<Disposition>>,
    ) {
        let Some(Wait { target, reply, .. }) = self.inbox.handoffs.wait.take_if(|w| w.key == key)
        else {
            return;
        };
        self.clear_mutation_progress();
        let lead = &target.authority.lead_id;
        let name = self.agent_name(lead);
        let verb = if reply { "Reply" } else { "Dismiss" };
        let subject = format!("{name} · turn {}", target.turn);
        match result {
            Ok(disposition) => {
                if disposition.is_some() {
                    // Queue admission isn't a new turn. Re-read before another
                    // action: only the authoritative row can supersede this
                    // handoff or re-enable replies after queue cancellation.
                    self.link.lists_due = true;
                    self.inbox
                        .handoffs
                        .drafts
                        .retain(|(h, _)| h.target != target);
                } else {
                    self.inbox
                        .handoffs
                        .retired
                        .insert(target.delivery_id.clone());
                }
                if self
                    .inbox
                    .handoffs
                    .selected
                    .as_ref()
                    .is_some_and(|h| h.target == target)
                {
                    if reply {
                        self.inbox.editor = Editor::default();
                    }
                    if self.handoff_detail_open() {
                        self.inbox.detail_open = false;
                    }
                }
                self.clamp_handoffs();
                let outcome = match disposition {
                    None => "Handoff dismissed",
                    Some(Disposition::Queued) => "Reply queued",
                    Some(Disposition::Sent | Disposition::Relaunched) => "Reply sent",
                };
                self.notice(Severity::Info, format!("{outcome} · {subject}"));
            }
            Err(OperationError::NotAttempted(error)) => {
                self.notice(
                    Severity::Error,
                    format!("{verb} not attempted · {subject}: {error}"),
                );
            }
            Err(OperationError::Refused(error)) => {
                self.notice(
                    Severity::Error,
                    format!("{verb} refused · {subject}: {error}"),
                );
            }
            Err(OperationError::Unconfirmed(error)) => {
                self.inbox
                    .handoffs
                    .uncertain
                    .insert(target.delivery_id.clone());
                self.recovery(
                    RecoveryOrigin::Mutation(if reply { "handoff reply to" } else { "dismiss handoff from" }, lead.clone()),
                    Severity::Error,
                    format!("{verb} not confirmed · {subject}"),
                    format!("{verb} not confirmed for {subject} ({lead}, delivery {}): {error}. Inspect the lead chat and Inbox. Demi did not retry.", target.delivery_id),
                );
            }
        }
    }

    fn handoff_waiting(&self, target: &HandoffTarget) -> bool {
        self.inbox
            .handoffs
            .wait
            .as_ref()
            .is_some_and(|w| w.target == *target)
            || match &self.pending {
                Some(Work::ReplyHandoff(p)) => &p.target == target,
                Some(Work::DismissHandoff(t)) => t == target,
                _ => false,
            }
    }

    pub(super) fn handoff_key(&mut self, key: KeyEvent) {
        use CrosstermKeyCode as K;
        let mode = self.inbox.handoffs.mode;
        let press = key.kind == KeyEventKind::Press && key.modifiers.is_empty();
        if key.code == K::Esc && press && mode != Mode::Reply {
            if mode == Mode::Dismiss {
                self.reset_handoff_review();
            } else {
                self.inbox_escape();
            }
            return;
        }
        let step = match key.code {
            K::PageDown => PROMPT_PAGE_ROWS as i16,
            K::PageUp => -(PROMPT_PAGE_ROWS as i16),
            K::Char('j') | K::Down if mode != Mode::Reply => 1,
            K::Char('k') | K::Up if mode != Mode::Reply => -1,
            _ => 0,
        };
        if step != 0 {
            self.inbox.prompt_scroll = self.inbox.prompt_scroll.saturating_add_signed(step);
            return;
        }
        if mode == Mode::Changed {
            if press && key.code == K::Char('y') && !self.inbox.editor.text().is_empty() {
                self.yank(self.inbox.editor.text());
            }
            return;
        }
        let bracket = match key.code {
            K::Char('[') if mode == Mode::Review => Some(-1),
            K::Char(']') if mode == Mode::Review => Some(1),
            _ => None,
        };
        if let Some(step) = alt_arrow_request(key).or(bracket) {
            if key.kind == KeyEventKind::Press {
                self.change_request(step);
            }
            return;
        }
        if mode == Mode::Reply {
            match self.inbox.editor.handle_key(key) {
                Outcome::Submit(_) if press => {}
                Outcome::Escape if press => return self.reset_handoff_review(),
                Outcome::ExternalEditor => {
                    return self.edit_externally(ExternalEditorTarget::Inbox);
                }
                Outcome::Yank(text) => return self.yank(text),
                _ => return,
            }
        }
        if press && key.code == K::Enter {
            if mode == Mode::Review || !self.inbox.handoffs.painted {
                self.inbox_review_enter(Instant::now());
                return;
            }
            if self.inbox_enter_waits(Instant::now()) {
                self.notice(Severity::Warning, "Pause or release Enter, then confirm.");
                return;
            }
        }
        if !press || !self.inbox.handoffs.painted {
            return;
        }
        let h = self.inbox.handoffs.selected.as_ref().unwrap();
        let target = h.target.clone();
        if self.current_handoff(&target) != Some(h) {
            self.invalidate_handoff_review();
            return;
        }
        if mode == Mode::Review && key.code == K::Char('o') {
            self.inbox.detail_open = false;
            self.desk_open_chat(target.authority.lead_id);
            return;
        }
        if self.handoff_waiting(&target)
            || self.inbox.handoffs.uncertain.contains(&target.delivery_id)
        {
            if key.code == K::Char('y') && !self.inbox.editor.text().is_empty() {
                self.yank(self.inbox.editor.text());
            }
            return;
        }
        match (mode, key.code) {
            (Mode::Review, K::Char('r')) if self.handoff_reply_block(h).is_none() => {
                if !self.inbox.editor.is_inserting() {
                    // A draft can also have been paused by Tab or disconnect
                    // halfway through a Normal-mode command.
                    self.inbox.editor.finish_edit();
                    self.inbox
                        .editor
                        .handle_key(KeyEvent::new(K::Char('i'), KeyModifiers::NONE));
                }
                self.inbox_enter_released();
                self.inbox.handoffs.mode = Mode::Reply;
            }
            (Mode::Review, K::Char('d')) => {
                self.inbox_enter_released();
                self.inbox.handoffs.mode = Mode::Dismiss;
            }
            (Mode::Dismiss, K::Enter) => {
                if self.queue(Work::DismissHandoff(target)) {
                    self.reset_handoff_review();
                }
            }
            (Mode::Reply, K::Enter) => {
                let text = self.inbox.editor.text();
                if let Some(reason) = self.handoff_reply_block(h) {
                    self.notice(Severity::Warning, reason);
                } else if text.trim().is_empty() || text.trim_start().starts_with('/') {
                    self.notice(Severity::Warning, "Write a message, not a slash command");
                } else if self.queue(Work::ReplyHandoff(HandoffReplyParams { target, text })) {
                    self.reset_handoff_review();
                }
            }
            _ => return,
        }
        self.inbox.handoffs.painted = false;
    }

    fn handoff_heading(&self, h: &BlockedHandoff, width: u16) -> Vec<Line<'static>> {
        let target = &h.target;
        let authority = &target.authority;
        let audience = if h.private { " · private" } else { "" };
        let lead = self.agent_label(&authority.lead_id, usize::from(width.saturating_sub(16)));
        let tag = compact_tail(&authority.lead_id.0, 7);
        let lead = if tag == lead {
            lead
        } else {
            format!("{lead} · {tag}")
        };
        let director = self.agent_label(
            &authority.director_id,
            usize::from(width.saturating_sub(22)),
        );
        let mut lines = vec![
            surface::title(
                &format!("Blocked handoff · turn {}{audience}", target.turn),
                theme::ATTENTION,
            ),
            surface::field("Lead", &lead),
        ];
        match authority.handler {
            ProjectHandler::Director => lines.push(surface::field(
                "Handler",
                &format!("{director} · delegated"),
            )),
            ProjectHandler::Owner => {
                lines.push(surface::field("Handler", "you · direct work"));
                lines.push(surface::field("Director", &director));
            }
        }
        surface::rows(lines, width)
    }

    pub(super) fn draw_handoff_preview(
        &self,
        frame: &mut ratatui::Frame<'_>,
        mut area: Rect,
        h: &BlockedHandoff,
    ) {
        take_rows(&mut area, 1);
        let mut rows = self.handoff_heading(h, area.width);
        rows.extend(inbox_preview(
            authored_rows(&h.body, area.width).into_iter(),
            usize::from(area.height).saturating_sub(rows.len()).min(4),
            area.width.into(),
        ));
        frame.render_widget(Paragraph::new(rows), area);
    }

    pub(super) fn draw_handoff(&mut self, frame: &mut ratatui::Frame<'_>, mut area: Rect) {
        let h = self.inbox.handoffs.selected.as_ref().unwrap();
        let target = &h.target;
        let mode = self.inbox.handoffs.mode;
        let stale = mode == Mode::Changed || self.current_handoff(target) != Some(h);
        let waiting = self.handoff_waiting(target);
        let uncertain = self.inbox.handoffs.uncertain.contains(&target.delivery_id);
        let blocked = self.handoff_reply_block(h);
        let draft = !self.inbox.editor.text().is_empty();
        let help = inbox_help_area(&mut area);
        let mut heading = self.handoff_heading(h, area.width);
        let mut context = Vec::new();
        let mut editor_rows = 0;
        let actions: &[(&str, &str)] = if stale {
            context.push("Handoff changed · review Inbox again");
            if draft { &[("y", "copy reply")] } else { &[] }
        } else if waiting || uncertain {
            if uncertain {
                context.push("Not confirmed · check Issues (Space l)");
            }
            if draft {
                &[("o", "Open lead"), ("y", "copy reply")]
            } else {
                &[("o", "Open lead")]
            }
        } else if mode == Mode::Dismiss {
            context.push("Dismiss this turn from Inbox?");
            context.push("No message. No change of handler.");
            if draft {
                context.push("Unsent reply stays here (s in Inbox).");
            }
            &[("Enter", "Dismiss"), ("Esc", "cancel")]
        } else if mode == Mode::Reply {
            context.push("Reply · new message to this lead");
            if target.authority.handler == ProjectHandler::Director {
                context.push("Director may see a prompt excerpt and the next result. No takeover.");
            } else {
                context.push("You remain the handler.");
            }
            if self
                .agent_telemetry(&target.authority.lead_id)
                .is_some_and(|row| matches!(row.lifecycle, Lifecycle::Parked { .. }))
            {
                context.push("Sending relaunches this parked lead.");
            }
            editor_rows = 4;
            if self.inbox.editor.is_inserting() {
                &[("Enter", "send"), ("Esc", "normal")]
            } else if self.inbox.editor.accepts_global_shortcuts() {
                &[("Enter", "send"), ("Esc", "back")]
            } else {
                &[("Esc", "cancel edit command")]
            }
        } else if let Some(blocked) = blocked {
            context.push(blocked);
            &[("o", "Open lead"), ("d", "Dismiss")]
        } else {
            if draft {
                context.push("Unsent reply · r to continue");
            }
            &[("o", "Open lead"), ("r", "Reply"), ("d", "Dismiss")]
        };
        if h.truncated {
            heading.push(surface::title(
                "Excerpt · open lead for context",
                theme::MUTED,
            ));
        }
        let context = surface::rows(
            context
                .into_iter()
                .map(|s| surface::title(s, surface::CONSEQUENCE)),
            area.width,
        );
        let needed = heading.len() + context.len() + editor_rows + 1;
        let fits = area.width >= 36 && usize::from(area.height) >= needed;
        if !fits {
            draw_inbox_help(frame, help, &[("", "Enlarge to act"), ("Esc", "back")]);
        } else {
            draw_inbox_help(frame, help, actions);
            let hints: &[(&str, &str)] = match mode {
                Mode::Reply if !stale => &[("PgUp/Dn", "scroll"), ("Ctrl+j", "newline")],
                Mode::Dismiss if !stale => &[("j/k", "scroll")],
                _ => &[("j/k", "scroll"), ("Esc", "back")],
            };
            if help.height >= 2 {
                draw_inbox_help(frame, Rect { height: 1, ..help }, hints);
            }
        }
        let title_area = take_rows(&mut area, heading.len() as u16);
        frame.render_widget(Paragraph::new(heading), title_area);
        let prompt_height = area
            .height
            .saturating_sub((context.len() + editor_rows) as u16);
        let prompt = take_rows(&mut area, prompt_height);
        self.hit_rects.inbox_prompt = prompt;
        let mut rows = if (stale || uncertain) && draft {
            let mut rows = vec![surface::title("Local reply · read only", theme::ACCENT)];
            rows.extend(surface::rows(
                surface::body(&self.inbox.editor.text(), Style::default()),
                prompt.width,
            ));
            rows
        } else {
            authored_rows(&h.body, prompt.width)
        };
        rows.push(Line::default());
        rows.extend(surface::rows(
            [
                surface::field("Lead ID", &target.authority.lead_id.0),
                surface::field("Director ID", &target.authority.director_id.0),
            ],
            prompt.width,
        ));
        let max = rows.len().saturating_sub(usize::from(prompt.height));
        self.inbox.prompt_scroll = self
            .inbox
            .prompt_scroll
            .min(max.min(u16::MAX as usize) as u16);
        frame.render_widget(
            Paragraph::new(rows).scroll((self.inbox.prompt_scroll, 0)),
            prompt,
        );
        let context_area = take_rows(&mut area, context.len() as u16);
        frame.render_widget(Paragraph::new(context), context_area);
        let active = self.input_owner() == InputOwner::Pane;
        if editor_rows > 0
            && let Some(cursor) =
                editor::draw_inline(&mut self.inbox.editor, area, frame.buffer_mut())
            && active
        {
            frame.set_cursor_position(cursor);
        }
        self.inbox.handoffs.painted = fits && active && !stale;
    }
}
