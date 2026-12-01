//! Owner attention is independent of parent delivery and transcript hydration.
//! Only a typed reply with frame evidence, or a deliberate action on a typed
//! card reached from the lead's live tail, can write a receipt.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEventKind};
use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::agent::Role;
use demi_protocol::ids::{AgentId, DeliveryId};
use demi_protocol::project::{LeadRepliesParams, LeadReply, LeadReplyPage, SeeLeadRepliesParams};
use demi_render::{selection::selected_text, theme, wrap};
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::board::safe_inline;
use super::mouse::wheel_delta;
use super::{App, Focus, Hydration, Link, StatusKind};
use crate::worker::Work;

const READ_HINT: &str = "New · r read";
pub(super) const PROJECT_HISTORY_GAP: &str = "History incomplete";

#[derive(Clone, PartialEq, Eq)]
struct Lead {
    root: AgentId,
    id: AgentId,
}

impl Lead {
    fn replies(&self, before: Option<DeliveryId>) -> LeadRepliesParams {
        LeadRepliesParams {
            root_id: self.root.clone(),
            lead_id: self.id.clone(),
            before,
        }
    }

    fn receipt(&self, ids: Vec<DeliveryId>) -> SeeLeadRepliesParams {
        SeeLeadRepliesParams {
            root_id: self.root.clone(),
            lead_id: self.id.clone(),
            ids,
        }
    }
}

#[derive(Default)]
struct Reader {
    index: usize,
    older_page: bool,
    scroll: usize,
    max_scroll: usize,
    /// An exact card and action painted together on the last frame.
    mark: Option<(DeliveryId, Rect)>,
    error: Option<String>,
}

#[derive(Default)]
pub(super) struct ProjectAttention {
    director: Option<AgentId>,
    lead: Option<Lead>,
    fresh: BTreeMap<AgentId, BTreeSet<AgentId>>,
    due_roots: BTreeSet<AgentId>,
    gaps: HashSet<AgentId>,
    page: Option<LeadReplyPage>,
    due_page: Option<LeadRepliesParams>,
    page_error: Option<String>,
    reader: Option<Reader>,
    tail_hit: Rect,
    rendered: Option<SeeLeadRepliesParams>,
    explicit: Option<SeeLeadRepliesParams>,
    writing: bool,
    /// Optional terminal reports revoke proof until a focus-gained event.
    terminal_blurred: bool,
    /// Do not automatically retry a write with an uncertain outcome.
    auto_blocked: HashSet<DeliveryId>,
}

impl App {
    pub(super) fn project_has_new(&self, root: &AgentId) -> bool {
        self.project_attention
            .fresh
            .get(root)
            .is_some_and(|ids| !ids.is_empty())
    }

    pub(super) fn lead_has_new(&self, root: &AgentId, lead: &AgentId) -> bool {
        self.project_attention
            .fresh
            .get(root)
            .is_some_and(|ids| ids.contains(lead))
    }

    pub(super) fn project_history_incomplete(&self, lead: &AgentId) -> bool {
        self.project_attention.gaps.contains(lead)
    }

    fn known_project_lead(&self, root: &AgentId, lead: &AgentId) -> bool {
        self.agents
            .iter()
            .any(|r| &r.id == lead && r.role == Role::Worker && r.parent_id.as_ref() == Some(root))
            && self
                .agents
                .iter()
                .any(|r| &r.id == root && r.role == Role::Director && r.parent_id.is_none())
    }

    pub(super) fn reconcile_project_attention(&mut self) {
        let director = self
            .selected
            .as_ref()
            .and_then(|selected| self.director_root_for(selected));
        let lead = self
            .selected
            .as_ref()
            .zip(director.as_ref())
            .and_then(|(id, root)| {
                self.known_project_lead(root, id).then(|| Lead {
                    root: root.clone(),
                    id: id.clone(),
                })
            });
        if self.project_attention.director != director {
            self.project_attention.director = director;
            self.refresh_project_attention();
        }
        if self.project_attention.lead != lead {
            self.close_project_reader();
            let book = &mut self.project_attention;
            book.lead = lead;
            book.page = None;
            book.page_error = None;
            book.due_page = None;
            self.refresh_project_page();
        }
    }

    pub(super) fn refresh_project_attention(&mut self) {
        // Active director and already consulted directors only. No query is
        // necessary merely because a different director exists.
        let book = &mut self.project_attention;
        book.due_roots.extend(book.fresh.keys().cloned());
        book.due_roots.extend(book.director.iter().cloned());
    }

    pub(super) fn refresh_directors_new_in_picker(&mut self) {
        let roots: Vec<_> = self
            .director_roots()
            .iter()
            .map(|row| row.id.clone())
            .collect();
        let book = &mut self.project_attention;
        for root in roots {
            // Watch it even if a Row arrives during the first read.
            book.fresh.entry(root.clone()).or_default();
            book.due_roots.insert(root);
        }
    }

    pub(super) fn project_replies_changed(&mut self, root: AgentId) {
        let book = &mut self.project_attention;
        if book.director.as_ref() == Some(&root) || book.fresh.contains_key(&root) {
            book.due_roots.insert(root);
        }
    }

    pub(super) fn note_project_gap(&mut self, id: &AgentId) {
        if let Some(root) = self.director_root_for(id)
            && self.known_project_lead(&root, id)
        {
            self.project_attention.gaps.insert(id.clone());
            self.invalidate_project_hits();
            self.dirty = true;
        }
    }

    pub(super) fn prune_project_attention(&mut self) {
        let agents = &self.agents;
        let book = &mut self.project_attention;
        book.fresh.retain(|root, leads| {
            leads.retain(|id| {
                agents.iter().any(|row| {
                    &row.id == id
                        && row.role == Role::Worker
                        && row.parent_id.as_ref() == Some(root)
                })
            });
            agents
                .iter()
                .any(|row| &row.id == root && row.role == Role::Director && row.parent_id.is_none())
        });
        book.gaps
            .retain(|lead| agents.iter().any(|row| &row.id == lead));
        book.due_roots
            .retain(|root| agents.iter().any(|row| &row.id == root));
        self.reconcile_project_attention();
    }

    fn refresh_project_page(&mut self) {
        let book = &mut self.project_attention;
        if book.reader.is_none()
            && let Some(lead) = &book.lead
        {
            if book
                .fresh
                .get(&lead.root)
                .is_some_and(|ids| ids.contains(&lead.id))
            {
                book.due_page = Some(lead.replies(None));
            } else {
                book.due_page = None;
                book.page = None;
            }
        }
    }

    pub(super) fn project_new_loaded(
        &mut self,
        root: AgentId,
        result: Result<Vec<AgentId>, String>,
    ) {
        // A successful read is authoritative at its own snapshot. A Row
        // arriving during it stays queued for a second read; don't starve
        // the first result while active workers continue publishing rows.
        if self.link.state == Link::Up
            && let Ok(ids) = result
            && self
                .agents
                .iter()
                .any(|r| r.id == root && r.role == Role::Director && r.parent_id.is_none())
        {
            let leads = ids
                .into_iter()
                .filter(|id| self.known_project_lead(&root, id))
                .collect();
            self.project_attention.fresh.insert(root.clone(), leads);
            if self
                .project_attention
                .lead
                .as_ref()
                .is_some_and(|lead| lead.root == root)
            {
                self.refresh_project_page();
            }
            self.dirty = true;
        }
    }

    pub(super) fn project_page_loaded(
        &mut self,
        params: LeadRepliesParams,
        result: Result<LeadReplyPage, String>,
    ) {
        let book = &mut self.project_attention;
        let Some(lead) = &book.lead else { return };
        if lead.root != params.root_id
            || lead.id != params.lead_id
            || self.link.state != Link::Up
            || (book.reader.is_some() && book.page.is_some() && params.before.is_none())
            || (book.reader.is_none() && params.before.is_some())
        {
            return;
        }
        match result {
            Ok(mut page) => {
                page.replies.retain(|reply| reply.result.id == lead.id);
                book.page = Some(page);
                book.page_error = None;
                if let Some(reader) = &mut book.reader {
                    reader.index = 0;
                    reader.older_page = params.before.is_some();
                    reader.scroll = 0;
                    reader.mark = None;
                    reader.error = None;
                }
            }
            Err(error) => {
                book.page_error = Some(format!("Could not load replies: {}", safe_inline(&error)));
            }
        }
        self.dirty = true;
    }

    pub(super) fn project_receipt_done(
        &mut self,
        params: SeeLeadRepliesParams,
        result: Result<(), String>,
    ) {
        let book = &mut self.project_attention;
        book.writing = false;
        book.rendered = None;
        book.due_roots.insert(params.root_id.clone());
        match result {
            Ok(()) => {
                if book
                    .lead
                    .as_ref()
                    .is_some_and(|lead| lead.root == params.root_id && lead.id == params.lead_id)
                    && let Some(page) = &mut book.page
                {
                    page.replies.retain(|reply| !params.ids.contains(&reply.id));
                    if let Some(reader) = &mut book.reader {
                        reader.scroll = 0;
                        reader.mark = None;
                        reader.error = None;
                        reader.index = reader.index.min(page.replies.len().saturating_sub(1));
                        if page.replies.is_empty() {
                            if let Some(before) = page.older_before.clone()
                                && let Some(lead) = &book.lead
                            {
                                book.due_page = Some(lead.replies(Some(before)));
                                book.page = None;
                            } else {
                                self.close_project_reader();
                            }
                        }
                    }
                }
            }
            Err(error) => {
                book.auto_blocked.extend(params.ids);
                let message = format!(
                    "Seen receipt uncertain: {}. Not retried.",
                    safe_inline(&error)
                );
                if book
                    .lead
                    .as_ref()
                    .is_some_and(|lead| lead.root == params.root_id && lead.id == params.lead_id)
                    && let Some(reader) = &mut book.reader
                {
                    reader.scroll = 0;
                    reader.error = Some(message.clone());
                }
                self.set_status_kind(StatusKind::Warning, message);
            }
        }
        self.dirty = true;
    }

    pub(super) fn project_work(&mut self) -> Option<Work> {
        if self.live_project_tail() {
            let book = &mut self.project_attention;
            // A queued manual action still needs the exact painted card. Auto
            // evidence cannot survive a modal or a pending transcript change.
            let receipt = if let Some(reader) = &book.reader {
                book.explicit.take().filter(|params| {
                    book.fresh
                        .get(&params.root_id)
                        .is_some_and(|ids| ids.contains(&params.lead_id))
                        && reader.mark.as_ref().is_some_and(|(id, _)| {
                            params.ids.as_slice() == std::slice::from_ref(id)
                        })
                })
            } else if !self.transcript.model_changed && self.copied_until.is_none() {
                book.rendered.take()
            } else {
                None
            };
            if let Some(receipt) = receipt {
                book.writing = true;
                return Some(Work::SeeLeadReplies(receipt));
            }
        }
        let book = &mut self.project_attention;
        book.explicit = None;
        book.rendered = None;
        if let Some(root) = book.due_roots.pop_first() {
            return Some(Work::NewLeadReplies(root));
        }
        book.due_page.take().map(Work::LeadReplies)
    }

    fn can_show_project_tail(&self) -> bool {
        self.visible
            && !self.project_attention.terminal_blurred
            && self.focus == Focus::Transcript
            && self.link.state == Link::Up
            && self.project_attention.lead.as_ref().is_some_and(|lead| {
                self.selected.as_ref() == Some(&lead.id)
                    && self.transcript.agent.as_ref() == Some(&lead.id)
            })
            && matches!(self.transcript.hydration, Hydration::Ready(_))
            && !self.chat_header.is_open()
            && !self.help
            && self.leader_deadline.is_none()
            && !self.panels.active()
            && !self.message.is_open()
            && self.remove.is_none()
            && self.director_create.is_none()
            && self.quit_confirmation.is_none()
            && self.popup.picker.is_none()
            && self.popup.picker_load.is_none()
            && self.popup.model_picker_load.is_none()
            && self.popup.deferred_slash.is_none()
            && !self.kill_armed()
    }

    fn live_project_tail(&self) -> bool {
        self.can_show_project_tail()
            && !self.hit_rects.transcript_hidden
            && !self.hit_rects.transcript_inner.is_empty()
            && self.transcript.view.scroll >= self.transcript.previous_max
    }

    /// Reserve a stable row while unread exists, avoiding a one-row scroll
    /// bounce when the user leaves the live tail. The affordance itself is
    /// painted only on the unobscured, focused tail.
    pub(super) fn project_tail_row(&self, screen: Rect, inner: Rect) -> Option<Rect> {
        let lead = self.project_attention.lead.as_ref()?;
        (inner.height >= 2
            && screen.bottom().saturating_sub(inner.y) >= 6 // excluding footer, must fit reader
            && usize::from(inner.width) >= READ_HINT.len()
            && self.selected.as_ref() == Some(&lead.id)
            && self.transcript.agent.as_ref() == Some(&lead.id)
            && self.lead_has_new(&lead.root, &lead.id))
        .then(|| Rect::new(inner.x, inner.bottom() - 1, inner.width, 1))
    }

    pub(super) fn project_terminal_focus(&mut self, focused: bool) {
        self.project_attention.terminal_blurred = !focused;
        if !focused {
            self.close_project_reader();
        }
        self.dirty = true;
    }

    pub(super) fn invalidate_project_hits(&mut self) {
        let book = &mut self.project_attention;
        book.tail_hit = Rect::default();
        book.rendered = None;
        // Explicit input originates in a painted frame. Ordinary redraws
        // regenerate reader.mark before dispatch; resize/handoff clear both.
        if let Some(reader) = &mut book.reader {
            reader.mark = None;
        }
    }

    pub(super) fn draw_project_tail(&mut self, frame: &mut ratatui::Frame<'_>, tail: Option<Rect>) {
        if self.project_reader_open() || !self.live_project_tail() {
            return;
        }
        if let Some(area) = tail {
            frame.render_widget(
                Paragraph::new(Span::styled(READ_HINT, theme::ATTENTION_BOLD)),
                area,
            );
            self.project_attention.tail_hit = area;
        }
    }

    /// Called after all widgets have finished drawing, before this frame is
    /// flushed. No receipt work is dispatched from within the draw.
    pub(super) fn capture_project_frame(&mut self, frame: &mut ratatui::Frame<'_>) {
        if self.project_reader_open()
            || !self.live_project_tail()
            || self.copied_until.is_some()
            || self.transcript.model_changed
            || self.project_attention.writing
        {
            return;
        }
        let book = &self.project_attention;
        let Some((lead, page)) = book.lead.as_ref().zip(book.page.as_ref()) else {
            return;
        };
        let inner = self.hit_rects.transcript_inner;
        let toast = self.message.preview();
        let view = &self.transcript.view;
        let copy_rows = view.visible_copy_rows(usize::from(inner.height));
        let entries = self.transcript.model.entries();
        let ids = view
            .fully_visible_items(usize::from(inner.height))
            .filter_map(|(item, rows)| {
                let item_rect = Rect::new(
                    inner.x,
                    inner.y + rows.start as u16,
                    inner.width,
                    rows.len() as u16,
                );
                if toast.intersects(item_rect) {
                    return None;
                }
                let SessionUpdate::AgentMessageChunk(chunk) = &entries.get(item as usize)?.update
                else {
                    return None;
                };
                let (Some(message_id), ContentBlock::Text(content)) =
                    (&chunk.message_id, &chunk.content)
                else {
                    return None;
                };
                let message_id = message_id.to_string();
                let reply = page.replies.iter().find(|reply| {
                    reply.result.id == lead.id
                        && !reply.result.truncated
                        && reply.result.status == demi_protocol::delivery::TurnStatus::Done
                        && reply.result.error.is_none()
                        && !book.auto_blocked.contains(&reply.id)
                        && reply.result.source_message_id.as_deref() == Some(message_id.as_str())
                        && reply.result.text == content.text
                })?;
                // Logical display provenance preserves soft-wrap whitespace,
                // but must not stand in for Markdown syntax/whitespace that
                // the renderer removed. Also verify the unobscured cell text:
                // provenance alone can outlive a clipped row or a placeholder.
                let source_rows = copy_rows.get(rows.clone())?;
                if content.text.chars().any(|ch| ch.is_control() && ch != '\n')
                    || selected_text(source_rows, (0, 0), (rows.len() - 1, usize::MAX))
                        != content.text
                {
                    return None;
                }
                let mut displayed = String::new();
                for row in rows {
                    for x in inner.x..inner.right() {
                        displayed.push_str(frame.buffer_mut()[(x, inner.y + row as u16)].symbol());
                    }
                }
                let raw = content.text.chars().filter(|ch| !ch.is_whitespace());
                (displayed.chars().any(|ch| !ch.is_whitespace())
                    && displayed.chars().filter(|ch| !ch.is_whitespace()).eq(raw))
                .then(|| reply.id.clone())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            self.project_attention.rendered = Some(lead.receipt(ids));
        }
    }

    pub(super) fn project_reader_open(&self) -> bool {
        self.project_attention.reader.is_some()
    }

    pub(super) fn close_project_reader(&mut self) {
        let book = &mut self.project_attention;
        book.explicit = None;
        let closed = book.reader.take();
        if closed.as_ref().is_some_and(|reader| reader.older_page) {
            // Reopening starts with the newest unseen result.
            book.page = None;
        }
        self.invalidate_project_hits();
        if closed.is_some() {
            self.refresh_project_page();
            self.dirty = true;
        }
    }

    fn open_project_reader(&mut self) -> bool {
        if self.project_attention.tail_hit.is_empty() || !self.live_project_tail() {
            return false;
        }
        let book = &mut self.project_attention;
        let Some(lead) = &book.lead else { return false };
        if book.page.is_none() || book.page_error.is_some() {
            book.due_page = Some(lead.replies(None));
            book.page_error = None;
        } else {
            book.due_page = None;
        }
        book.reader = Some(Reader::default());
        book.rendered = None;
        self.transcript_drag = None;
        self.dirty = true;
        true
    }

    fn reader_reply(&self) -> Option<&LeadReply> {
        let book = &self.project_attention;
        book.page.as_ref()?.replies.get(book.reader.as_ref()?.index)
    }

    fn mark_project_reply(&mut self) {
        let book = &self.project_attention;
        if book.writing || !self.live_project_tail() {
            return;
        }
        if let Some((id, _)) = book.reader.as_ref().and_then(|reader| reader.mark.as_ref())
            && self.reader_reply().is_some_and(|reply| &reply.id == id)
            && let Some(lead) = &book.lead
        {
            self.project_attention.explicit = Some(lead.receipt(vec![id.clone()]));
        }
    }

    fn scroll_project_reader(&mut self, delta: isize) {
        if let Some(reader) = &mut self.project_attention.reader {
            reader.scroll = reader
                .scroll
                .saturating_add_signed(delta)
                .min(reader.max_scroll);
            reader.mark = None;
            self.dirty = true;
        }
    }

    fn next_project_reply(&mut self, next: bool) {
        let book = &mut self.project_attention;
        let Some(reader) = &mut book.reader else {
            return;
        };
        if book.writing || book.due_page.is_some() {
            return;
        }
        if !next && reader.index == 0 && reader.older_page {
            if let Some(lead) = &book.lead {
                book.due_page = Some(lead.replies(None));
                book.page = None;
            }
        } else if let Some(page) = &book.page {
            if !next {
                reader.index = reader.index.saturating_sub(1);
            } else if reader.index + 1 < page.replies.len() {
                reader.index += 1;
            } else if let (Some(lead), Some(before)) = (&book.lead, page.older_before.clone()) {
                book.due_page = Some(lead.replies(Some(before)));
                book.page = None;
            }
        }
        reader.scroll = 0;
        reader.mark = None;
        reader.error = None;
        self.dirty = true;
    }

    pub(super) fn project_reader_key(&mut self, key: KeyEvent) -> bool {
        if !self.project_reader_open() {
            return key.modifiers.is_empty()
                && key.kind == KeyEventKind::Press
                && key.code == KeyCode::Char('r')
                && self.open_project_reader();
        }
        if key.modifiers.is_empty() {
            match key.code {
                KeyCode::Esc => self.close_project_reader(),
                KeyCode::Up | KeyCode::Char('k') => self.scroll_project_reader(-1),
                KeyCode::Down | KeyCode::Char('j') => self.scroll_project_reader(1),
                KeyCode::PageUp => self.scroll_project_reader(-8),
                KeyCode::PageDown => self.scroll_project_reader(8),
                KeyCode::Char('p') if key.kind == KeyEventKind::Press => {
                    self.next_project_reply(false)
                }
                KeyCode::Char('n') if key.kind == KeyEventKind::Press => {
                    self.next_project_reply(true)
                }
                KeyCode::Char('m') if key.kind == KeyEventKind::Press => self.mark_project_reply(),
                _ => {}
            }
        }
        true
    }

    pub(super) fn project_reader_mouse(&mut self, kind: MouseEventKind, at: Position) -> bool {
        if let Some(reader) = &self.project_attention.reader {
            if let Some(delta) = wheel_delta(kind) {
                self.scroll_project_reader(delta);
            } else if kind == MouseEventKind::Down(MouseButton::Left)
                && reader
                    .mark
                    .as_ref()
                    .is_some_and(|(_, rect)| rect.contains(at))
            {
                self.mark_project_reply();
            }
            return true;
        }
        kind == MouseEventKind::Down(MouseButton::Left)
            && self.project_attention.tail_hit.contains(at)
            && self.open_project_reader()
    }

    pub(super) fn draw_project_reader(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        if !self.project_reader_open() {
            return;
        }
        // The reader was invoked from the live tail and owns scrolling while
        // open. A target, connection, hydration or focus change revokes it.
        if !self.live_project_tail() {
            self.close_project_reader();
            return;
        }
        let older_boundary = self
            .project_attention
            .reader
            .as_ref()
            .is_some_and(|reader| reader.older_page && reader.index == 0);
        let title = if older_boundary {
            " Older page · p newest "
        } else {
            " New project reply "
        };
        let block = Block::bordered().border_style(theme::ACCENT).title(title);
        let content = block.inner(area);
        if content.height < 3 || content.width < 10 {
            self.close_project_reader();
            return;
        }
        let book = &self.project_attention;
        let still_new = book
            .lead
            .as_ref()
            .is_some_and(|lead| self.lead_has_new(&lead.root, &lead.id));
        let width = usize::from(content.width);
        let body_rows = usize::from(content.height - 2);
        let mut lines = Vec::new();
        if book
            .lead
            .as_ref()
            .is_some_and(|lead| self.project_history_incomplete(&lead.id))
        {
            lines.extend(wrap::wrap_line(
                Line::styled(PROJECT_HISTORY_GAP, theme::ATTENTION),
                width,
            ));
        }
        let (heading, id, truncated) = if let Some(reply) = self.reader_reply() {
            let result = &reply.result;
            if result.truncated {
                lines.extend(wrap::wrap_line(
                    Line::styled(
                        "Result text truncated · full text may be in the lead chat.",
                        theme::ATTENTION,
                    ),
                    width,
                ));
            }
            if let Some(error) = &result.error {
                lines.extend(wrap::wrap_line(
                    Line::styled(safe_inline(error), theme::ATTENTION),
                    width,
                ));
            }
            for text in result.text.split('\n') {
                lines.extend(wrap::wrap_line(Line::from(safe_inline(text)), width));
            }
            (
                format!(
                    "{} · turn {} · {:?}",
                    safe_inline(&result.name),
                    result.turn,
                    result.status
                ),
                Some(reply.id.clone()),
                result.truncated,
            )
        } else {
            lines.extend(wrap::wrap_line(
                Line::from(
                    book.page_error
                        .as_deref()
                        .unwrap_or_else(|| {
                            if book.page.is_some() {
                                "No more new replies."
                            } else {
                                "Loading reply…"
                            }
                        })
                        .to_owned(),
                ),
                width,
            ));
            ("New reply".into(), None, false)
        };
        let book = &mut self.project_attention;
        let reader = book.reader.as_mut().expect("reader open");
        if let Some(error) = &reader.error {
            lines.splice(
                0..0,
                wrap::wrap_line(Line::styled(error.clone(), theme::ATTENTION), width),
            );
        }
        reader.max_scroll = lines.len().saturating_sub(body_rows);
        reader.scroll = reader.scroll.min(reader.max_scroll);
        let body = Rect::new(content.x, content.y + 1, content.width, content.height - 2);
        let menu = Rect::new(content.x, body.bottom(), content.width, 1);
        let action = if truncated {
            if width >= "m acknowledge excerpt".len() {
                "m acknowledge excerpt"
            } else {
                "m ack excerpt"
            }
        } else {
            "m mark seen"
        };
        let controls = if book.writing {
            if truncated {
                "Acknowledging excerpt…"
            } else {
                "Marking seen…"
            }
            .to_owned()
        } else if !still_new {
            "No unseen replies · Esc close".to_owned()
        } else if id.is_some() && width >= action.len() {
            reader.mark = id.map(|id| (id, Rect::new(menu.x, menu.y, action.len() as u16, 1)));
            format!("{action} · Esc close · ↑↓ scroll · n/p replies")
        } else {
            "Esc close".to_owned()
        };
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new(wrap::truncate(
                Line::styled(heading, theme::ATTENTION_BOLD),
                width,
            )),
            Rect::new(content.x, content.y, content.width, 1),
        );
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .skip(reader.scroll)
                    .take(body_rows)
                    .collect::<Vec<_>>(),
            ),
            body,
        );
        frame.render_widget(Paragraph::new(Line::styled(controls, theme::ACCENT)), menu);
    }
}

#[cfg(test)]
mod tests;
