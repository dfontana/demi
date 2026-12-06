//! New is a distinct lane from both parent delivery and explicit folds.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::agent::Role;
use demi_protocol::ids::{AgentId, DeliveryId};
use demi_protocol::project::{MAX_LEAD_REPLY_BATCH, SeeLeadRepliesParams};
use demi_render::selection::selected_text;
use ratatui::layout::Rect;

use super::board::safe_inline;
use super::{App, Focus, Hydration, Link, message::Severity};
use crate::worker::Work;

pub(super) const PROJECT_HISTORY_GAP: &str = "History incomplete";

#[derive(Clone, PartialEq, Eq)]
struct Lead {
    root: AgentId,
    id: AgentId,
}

#[derive(Default)]
pub(super) struct ProjectAttention {
    director: Option<AgentId>,
    lead: Option<Lead>,
    fresh: BTreeMap<AgentId, BTreeSet<AgentId>>,
    due_roots: BTreeSet<AgentId>,
    gaps: HashSet<AgentId>,
    rendered: Option<SeeLeadRepliesParams>,
    terminal_blurred: bool,
    /// Layout actions don't rearm receipts for replies that were already
    /// known. A later settlement while this chat is away is still new.
    layout_only_through: BTreeMap<AgentId, u32>,
    /// Do not retry a write whose outcome was uncertain.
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
            self.project_attention.lead = lead;
            self.invalidate_project_hits();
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

    pub(super) fn project_lead_row(&mut self, root: &AgentId) {
        self.project_replies_changed(root.clone());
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
        book.layout_only_through
            .retain(|id, _| agents.iter().any(|row| &row.id == id));
        self.reconcile_project_attention();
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
            self.dirty = true;
        }
    }

    pub(super) fn project_receipt_done(
        &mut self,
        params: SeeLeadRepliesParams,
        result: Result<(), String>,
    ) {
        let book = &mut self.project_attention;
        book.rendered = None;
        book.due_roots.insert(params.root_id);
        if result.is_ok() {
            if self.transcript.agent.as_ref() == Some(&params.lead_id) {
                for id in params.ids {
                    if let Some(entry) = self.chat.replies.get_mut(&id) {
                        entry.seen = true;
                    }
                }
                self.refresh_chat();
            }
        } else if let Err(error) = result {
            book.auto_blocked.extend(params.ids);
            self.notice(
                Severity::Warning,
                format!(
                    "Seen receipt uncertain: {}. Not retried.",
                    safe_inline(&error)
                ),
            );
        }
        self.dirty = true;
    }

    pub(super) fn project_explicit_done(&mut self, id: &DeliveryId, confirmed: bool) {
        if confirmed {
            self.project_attention.auto_blocked.remove(id);
        } else {
            self.project_attention.auto_blocked.insert(id.clone());
        }
    }

    pub(super) fn project_work(&mut self) -> Option<Work> {
        if let Some(work) = self.chat_work() {
            return Some(work);
        }
        let live_tail = self.live_project_tail();
        let book = &mut self.project_attention;
        if let Some(receipt) = book.rendered.take().filter(|_| live_tail) {
            return Some(Work::SeeLeadReplies(receipt));
        }
        book.due_roots.pop_first().map(Work::NewLeadReplies)
    }

    pub(super) fn project_layout_only(&mut self) {
        self.suppress_layout_receipts();
        self.invalidate_project_hits();
    }

    /// A marker press suppresses passive receipts, but does not change the painted layout.
    pub(super) fn suppress_layout_receipts(&mut self) {
        self.project_attention.rendered = None;
        if let Some(id) = &self.transcript.agent {
            let through = if self.chat.ready {
                self.chat
                    .replies
                    .values()
                    .map(|entry| entry.reply.result.turn)
                    .max()
                    .unwrap_or(0)
            } else {
                u32::MAX
            };
            self.project_attention
                .layout_only_through
                .insert(id.clone(), through);
        }
    }

    pub(super) fn rearm_project_tail(&mut self) {
        if let Some(id) = &self.transcript.agent {
            self.project_attention.layout_only_through.remove(id);
        }
        self.invalidate_project_hits();
        self.dirty = true;
    }

    pub(super) fn can_use_chat_controls(&self) -> bool {
        self.focus == Focus::Transcript && self.chat_controls_visible()
    }

    pub(super) fn chat_controls_visible(&self) -> bool {
        self.visible
            && !self.project_attention.terminal_blurred
            && self.link.state == Link::Up
            && self.chat_transcript_selected()
            && matches!(self.transcript.hydration, Hydration::Ready(_))
            && !self.chat_header.is_open()
            && !self.help
            && self.leader.is_none()
            && !self.panels.active()
            && !self.message.is_open()
            && self.remove.is_none()
            && self.director_create.is_none()
            && self.quit_confirmation.is_none()
            && self.popup.picker.is_none()
            && self.popup.picker_load.is_none()
            && self.popup.model_picker_load.is_none()
            && self.popup.deferred_slash.is_none()
    }

    fn live_project_tail(&self) -> bool {
        self.can_use_chat_controls()
            && self.project_attention.lead.is_some()
            && !self.transcript.model_changed
            && self.copied_until.is_none()
            && !self.older_history_pending()
            && !self.hit_rects.transcript_hidden
            && !self.hit_rects.transcript_inner.is_empty()
            && self.transcript.view.scroll >= self.transcript.previous_max
    }

    pub(super) fn project_terminal_focus(&mut self, focused: bool) {
        self.project_attention.terminal_blurred = !focused;
        if !focused {
            self.cancel_chat_intent();
            self.transcript_drag = None;
        }
        self.dirty = true;
    }

    pub(super) fn invalidate_project_hits(&mut self) {
        self.clear_project_paint();
        self.discard_indicator_drag();
        self.discard_indicator_intent();
    }

    pub(super) fn clear_project_paint(&mut self) {
        self.project_attention.rendered = None;
        self.invalidate_chat_paint();
    }

    /// Only normalized, exact-source content, fully visible and unobscured
    /// after all widgets draw, can supply passive live-tail evidence.
    pub(super) fn capture_project_frame(&mut self, frame: &mut ratatui::Frame<'_>) {
        self.capture_chat_selection(frame);
        if !self.live_project_tail() {
            return;
        }
        let book = &self.project_attention;
        let Some(lead) = &book.lead else { return };
        if self.chat.lead.as_ref() != Some(&lead.root) {
            return;
        }
        let inner = self.hit_rects.transcript_inner;
        let toast = self.message.preview();
        let view = &self.transcript.view;
        let height = usize::from(inner.height);
        let copy_rows = view.visible_copy_rows(height);
        let entries = self.transcript.model.entries();
        let ids = view
            .fully_visible_bodies(height)
            .filter_map(|(item, rows, gutter)| {
                let item_rect = Rect::new(
                    inner.x,
                    inner.y + rows.start as u16,
                    inner.width,
                    rows.len() as u16,
                );
                if toast.intersects(item_rect) {
                    return None;
                }
                let key = self.chat.keys.get(&item)?;
                let SessionUpdate::AgentMessageChunk(chunk) = &entries.get(item as usize)?.update
                else {
                    return None;
                };
                let ContentBlock::Text(content) = &chunk.content else {
                    return None;
                };
                let entry = self.exact_assistant_reply(key)?;
                let reply = &entry.reply;
                if reply.result.id != lead.id
                    || book
                        .layout_only_through
                        .get(&lead.id)
                        .is_some_and(|turn| reply.result.turn <= *turn)
                    || entry.seen
                    || reply.result.truncated
                    || reply.result.status != demi_protocol::delivery::TurnStatus::Done
                    || reply.result.error.is_some()
                    || book.auto_blocked.contains(&reply.id)
                    || reply.result.text != content.text
                {
                    return None;
                }
                // Identity is typed; text comparison is only display proof.
                // Provenance for copy alone may outlive a placeholder or clip.
                let source_rows = copy_rows.get(rows.clone())?;
                if content.text.chars().any(|ch| ch.is_control() && ch != '\n')
                    || selected_text(source_rows, (0, 0), (rows.len() - 1, usize::MAX))
                        != content.text
                {
                    return None;
                }
                let mut displayed = String::new();
                for row in rows {
                    if let Some(rail) = &gutter
                        && (rail.end > usize::from(inner.width)
                            || frame.buffer_mut()
                                [(inner.x + rail.start as u16, inner.y + row as u16)]
                                .symbol()
                                != "│")
                    {
                        return None;
                    }
                    for offset in 0..usize::from(inner.width) {
                        if !gutter.as_ref().is_some_and(|rail| rail.contains(&offset)) {
                            displayed.push_str(
                                frame.buffer_mut()[(inner.x + offset as u16, inner.y + row as u16)]
                                    .symbol(),
                            );
                        }
                    }
                }
                let raw = content.text.chars().filter(|ch| !ch.is_whitespace());
                (displayed.chars().any(|ch| !ch.is_whitespace())
                    && displayed.chars().filter(|ch| !ch.is_whitespace()).eq(raw))
                .then(|| reply.id.clone())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(MAX_LEAD_REPLY_BATCH)
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            self.project_attention.rendered = Some(SeeLeadRepliesParams {
                root_id: lead.root.clone(),
                lead_id: lead.id.clone(),
                ids,
            });
        }
    }
}

#[cfg(test)]
mod tests;
