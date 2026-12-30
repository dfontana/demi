//! Opaque file references live with an agent's chat draft, never in the
//! editor, its undo/history, or the queue's text-only take-back path.

use std::collections::HashMap;
use std::time::Instant;

use demi_protocol::agent::{AgentRow, Lifecycle, Role, RunStatus};
use demi_protocol::attachment::{AttachmentDraft, AttachmentRef, AttachmentSendParams, MAX_FILES};
use demi_protocol::authority::{AuthorityFence, ProjectAuthority};
use demi_protocol::daemon::SendMode;
use demi_protocol::ids::AgentId;

use super::drafts::DraftScope;
use super::message::Severity;
use super::text::{ComposerText, classify_input};
use super::{App, Submission};

pub(super) fn append_refs(current: &mut Vec<AttachmentRef>, refs: Vec<AttachmentRef>) -> bool {
    if refs.is_empty()
        || refs.len() + current.len() > MAX_FILES
        || refs.iter().enumerate().any(|(index, item)| {
            refs[..index]
                .iter()
                .chain(current.iter())
                .any(|old| old.id == item.id)
        })
    {
        return false;
    }
    current.extend(refs);
    true
}

#[derive(Default)]
pub(super) struct Attachments {
    pub(super) generation: Option<String>,
    drafts: HashMap<AgentId, Slot>,
    /// Last report of an Enter burst fenced by a transfer or file action.
    pub(super) fenced_enter: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AttachmentTarget {
    pub(super) draft: AttachmentDraft,
    pub(super) writer_launch: u32,
    pub(super) conversation_generation: u32,
    attempt: u64,
}

#[derive(Clone)]
pub(super) struct AttachmentSubmission {
    pub(super) params: AttachmentSendParams,
    attempt: u64,
}

#[derive(PartialEq, Eq)]
struct Audience {
    role: Role,
    authority: Option<ProjectAuthority>,
    live_handoff: bool,
}

struct Slot {
    draft: AttachmentDraft,
    audience: Audience,
    // Stop/park, attach, /new or a gap ends an in-progress attempt. The
    // committed refs belong to this draft and audience, not to a writer.
    conversation: u32,
    attempt: u64,
    writer_launch: Option<u32>,
    cache_valid: bool,
    refs: Vec<AttachmentRef>,
}

fn live_launch(row: &AgentRow) -> Option<u32> {
    row.attachment_writer.filter(|&launch| {
        launch != 0
            && row
                .conversation
                .is_none_or(|epoch| epoch.launch == launch && epoch.first_launch <= launch)
    })
}

impl Slot {
    fn refs_match(&self, params: &AttachmentSendParams) -> bool {
        !self.refs.is_empty()
            && self
                .refs
                .iter()
                .map(|item| &item.id)
                .eq(&params.attachments)
    }
}

impl App {
    fn addressed_attachment_chat(&self) -> Option<&AgentId> {
        let id = self.editor_agent.as_ref()?;
        (self.composer_owns_input()
            && matches!(self.live_composer_address(), Some(DraftScope::Chat(at)) if &at == id))
        .then_some(id)
    }

    pub(super) fn current_attachment_refs(&self) -> &[AttachmentRef] {
        let Some(DraftScope::Chat(id)) = self.current_prompt_scope() else {
            return &[];
        };
        if !matches!(self.live_composer_address(), Some(DraftScope::Chat(at)) if at == id) {
            return &[];
        }
        self.attachments
            .drafts
            .get(&id)
            .map_or(&[], |slot| slot.refs.as_slice())
    }

    pub(super) fn has_attachment_refs(&self, id: &AgentId) -> bool {
        self.attachments
            .drafts
            .get(id)
            .is_some_and(|slot| !slot.refs.is_empty())
    }

    pub(super) fn attachment_needs_reimport(&self, id: &AgentId) -> bool {
        self.attachments.drafts.get(id).is_some_and(|slot| {
            !slot.refs.is_empty() && self.attachment_reimport_reason(slot).is_some()
        })
    }

    pub(super) fn attachment_footer_hint(&self, id: &AgentId) -> Option<&'static str> {
        if !self.has_attachment_refs(id) {
            return None;
        }
        if self.fresh_offered(id) && self.editor.text().trim() == "/new" {
            return Some("Enter review /new");
        }
        if self.attachment_check_exists(id) {
            return Some("Enter inspect");
        }
        if self.attachment_needs_reimport(id) {
            return Some("Alt+d remove");
        }
        let ready = self.attachment_live_chat(id).is_some_and(|row| {
            live_launch(row).is_some()
                && row.status == RunStatus::Idle
                && row.held == 0
                && row.queued.is_empty()
        });
        (!ready).then_some("Wait to send")
    }

    fn attachment_reimport_reason(&self, slot: &Slot) -> Option<&'static str> {
        if !self.attachment_slot_current(&slot.draft) {
            return Some("Attachment draft expired · Alt+d remove");
        }
        if self.link.feed.is_none() || !self.telemetry_current() {
            return None;
        }
        let row = self.agent_telemetry(&slot.draft.id)?;
        let changed = if row.role != slot.audience.role {
            true
        } else if let Some(authority) = self.direct_ready_authority(&row.id) {
            Some(&authority) != slot.audience.authority.as_ref()
        } else {
            // A confirmed standalone worker is different from an incomplete
            // branch snapshot, a pending transfer or an offline connection.
            slot.audience.authority.is_some() && self.attachment_standalone(row)
        };
        changed.then_some("Attachment audience changed · Alt+d remove")
    }

    pub(super) fn attachment_draft_ids(&self) -> impl Iterator<Item = &AgentId> {
        self.attachments
            .drafts
            .iter()
            .filter_map(|(id, slot)| (!slot.refs.is_empty()).then_some(id))
    }

    pub(super) fn has_attachment_draft_identity(&self, draft: &AttachmentDraft) -> bool {
        self.attachments
            .drafts
            .get(&draft.id)
            .is_some_and(|slot| slot.draft == *draft)
    }

    pub(super) fn apply_attachment_generation(&mut self, generation: Option<String>) {
        if self.attachments.generation != generation {
            self.dirty = true;
            self.invalidate_project_files(generation.as_deref());
            self.attachments.generation = generation;
            let current = self.attachments.generation.as_ref();
            for slot in self.attachments.drafts.values_mut() {
                // An authoritative change invalidates existing refs even if
                // a later snapshot advertises the same token again. Keep the
                // chips so a subsequent Enter cannot silently send just text.
                slot.cache_valid &= current == Some(&slot.draft.cache_generation);
            }
        }
    }

    fn attachment_import_context(
        &self,
    ) -> Option<(&AgentId, Audience, &str, Option<AuthorityFence>, u32)> {
        let id = self.addressed_attachment_chat()?;
        if !self.editor.is_inserting()
            || self.action.is_some()
            || self.mutation_pending()
            || self.tree_interrupt_pending(id)
            || self.chat_draft_is_unconfirmed()
            || self.current_attachment_refs().len() >= MAX_FILES
        {
            return None;
        }
        let generation = self.attachments.generation.as_deref()?;
        let row = self.attachment_live_chat(id)?;
        let fence = self.direct_send_admission(id).ok()?;
        let writer_launch = live_launch(row)?;
        Some((
            id,
            self.attachment_audience(row)?,
            generation,
            fence,
            writer_launch,
        ))
    }

    fn attachment_live_chat(&self, id: &AgentId) -> Option<&AgentRow> {
        if self.link.feed.is_none()
            || !self.telemetry_current()
            || !self.conversation_row_current(id)
        {
            return None;
        }
        let row = self.agent_telemetry(id)?;
        // A director is eligible only in its own General, with an observed
        // conversation. A demoted worker may retain a conversation fence.
        let eligible = match row.role {
            Role::Director => {
                row.parent_id.is_none()
                    && row.depth == 0
                    && row.conversation.is_some()
                    && row.project_authority.is_none()
            }
            Role::Worker => true,
        };
        (eligible
            && row.lifecycle == Lifecycle::Running
            && row.open_requests == 0
            && !self.inbox.requests.iter().any(|r| &r.agent_id == id))
        .then_some(row)
    }

    fn attachment_standalone(&self, row: &AgentRow) -> bool {
        // An unverified parent edge doesn't establish a standalone chat.
        // Unlike ordinary navigation, don’t let uncertain ancestry arm a
        // terminal request that can transfer file contents to this host.
        let mut root = row;
        if row.parent_id.is_some() {
            let forest = super::tree::row_forest(&self.agents);
            for edge in forest.lineage(&row.id) {
                let Some(index) = edge.unique() else {
                    return false;
                };
                root = &self.agents[index];
            }
        }
        root.parent_id.is_none() && root.role == Role::Worker && row.project_authority.is_none()
    }

    fn attachment_audience(&self, row: &AgentRow) -> Option<Audience> {
        let authority = self.direct_current_send_authority(&row.id).ok()?;
        if row.role == Role::Worker && authority.is_none() && !self.attachment_standalone(row) {
            return None;
        }
        Some(Audience {
            role: row.role,
            live_handoff: authority.is_some() && self.direct.live_supported,
            authority,
        })
    }

    /// Observe each relevant feed update, not just the final row after a
    /// drain. A writer or audience can disappear and return in one batch.
    pub(super) fn observe_attachment_context(&mut self) {
        self.observe_project_file_context();
        let changed: Vec<_> = self
            .attachments
            .drafts
            .values()
            .filter_map(|slot| {
                let row = self.attachment_live_chat(&slot.draft.id);
                let writer = row.and_then(live_launch);
                let conversation = self.conversation_generation(&slot.draft.id);
                (conversation != slot.conversation
                    || writer != slot.writer_launch
                    || !self.attachment_slot_current(&slot.draft)
                    || row.and_then(|row| self.attachment_audience(row)).as_ref()
                        != Some(&slot.audience))
                .then(|| (slot.draft.id.clone(), conversation, writer))
            })
            .collect();
        for (id, conversation, writer) in changed {
            let slot = self.attachments.drafts.get_mut(&id).unwrap();
            slot.conversation = conversation;
            slot.writer_launch = writer;
            slot.attempt = slot.attempt.wrapping_add(1);
        }
    }

    pub(super) fn attachment_import_target(&mut self) -> Option<AttachmentTarget> {
        let (id, audience, generation, authority, writer_launch) =
            self.attachment_import_context()?;
        let conversation = self.conversation_generation(id);
        if let Some(slot) = self.attachments.drafts.get(id) {
            if self.attachment_slot_current(&slot.draft) && slot.audience == audience {
                return Some(AttachmentTarget {
                    draft: slot.draft.clone(),
                    writer_launch,
                    conversation_generation: conversation,
                    attempt: slot.attempt,
                });
            }
            if !slot.refs.is_empty() {
                return None;
            }
        }
        let draft = AttachmentDraft {
            id: id.clone(),
            draft_id: crate::operation_id::new_id().ok()?,
            authority,
            cache_generation: generation.to_owned(),
        };
        self.attachments.drafts.insert(
            draft.id.clone(),
            Slot {
                draft: draft.clone(),
                conversation,
                audience,
                attempt: 0,
                writer_launch: Some(writer_launch),
                cache_valid: true,
                refs: Vec::new(),
            },
        );
        Some(AttachmentTarget {
            draft,
            writer_launch,
            conversation_generation: conversation,
            attempt: 0,
        })
    }

    pub(super) fn attachment_target_is_current(&self, target: &AttachmentTarget) -> bool {
        let Some((id, audience, _, _, writer_launch)) = self.attachment_import_context() else {
            return false;
        };
        id == &target.draft.id
            && writer_launch == target.writer_launch
            && self.conversation_generation(id) == target.conversation_generation
            && self.attachment_slot_current(&target.draft)
            && self
                .attachments
                .drafts
                .get(id)
                .is_some_and(|slot| slot.attempt == target.attempt && slot.audience == audience)
    }

    fn attachment_slot_current(&self, target: &AttachmentDraft) -> bool {
        self.attachments.drafts.get(&target.id).is_some_and(|slot| {
            slot.cache_valid
                && slot.draft == *target
                && self.attachments.generation.as_ref() == Some(&target.cache_generation)
        })
    }

    pub(super) fn append_attachment_refs(
        &mut self,
        target: &AttachmentTarget,
        refs: Vec<AttachmentRef>,
    ) -> bool {
        if !self.attachment_target_is_current(target) {
            return false;
        }
        let slot = self.attachments.drafts.get_mut(&target.draft.id).unwrap();
        if !append_refs(&mut slot.refs, refs) {
            return false;
        }
        self.editor_revision += 1;
        self.history_pos = None;
        self.dirty = true;
        true
    }

    pub(super) fn remove_last_attachment(&mut self) -> bool {
        let Some(id) = self.addressed_attachment_chat().cloned() else {
            return false;
        };
        if !self.has_attachment_refs(&id) {
            return false;
        }
        if !self.drain_feed() || self.addressed_attachment_chat() != Some(&id) {
            self.notice(
                Severity::Warning,
                "Draft context changed; no attachment removed",
            );
            return false;
        }
        if self.attachment_send_pending(&id) {
            self.pending_submission_notice();
            return false;
        }
        let guard = self.chat_draft_is_unconfirmed();
        let slot = self.attachments.drafts.get_mut(&id).unwrap();
        slot.refs.pop();
        if slot.refs.is_empty() && !guard {
            self.attachments.drafts.remove(&id);
        }
        self.editor_revision += 1;
        self.notice(Severity::Info, "Attachment removed from draft");
        true
    }

    pub(super) fn leave_attachment_chat(&mut self, id: &AgentId) {
        self.forget_empty_attachment_draft(id);
        if let Some(slot) = self.attachments.drafts.get_mut(id) {
            // Even A → B → A is a new visit, not a staging or Send retry.
            slot.attempt = slot.attempt.wrapping_add(1);
        }
    }

    pub(super) fn discard_removed_chat_attachments(&mut self, id: &AgentId) {
        self.attachments.drafts.remove(id);
    }

    pub(super) fn forget_empty_attachment_draft(&mut self, id: &AgentId) {
        if !self.has_attachment_refs(id) && !self.attachment_check_exists(id) {
            self.attachments.drafts.remove(id);
        }
    }

    fn attachment_send_witness(&self, slot: &Slot) -> Result<(&AgentRow, u32), &'static str> {
        if let Some(reason) = self.attachment_reimport_reason(slot) {
            return Err(reason);
        }
        let row = self
            .attachment_live_chat(&slot.draft.id)
            .ok_or("Attachments require a live chat without pending decisions; draft kept")?;
        let audience = self
            .attachment_audience(row)
            .ok_or("Attachment audience or owner decision needs checking; draft kept")?;
        if audience != slot.audience {
            return Err("Attachment audience cannot be confirmed; draft kept");
        }
        let writer = live_launch(row).ok_or("Attachment writer not ready · draft kept")?;
        Ok((row, writer))
    }

    pub(super) fn prepare_attachment_send(
        &self,
        send: &mut Submission,
    ) -> Result<(), &'static str> {
        let slot = self
            .attachments
            .drafts
            .get(&send.id)
            .filter(|s| !s.refs.is_empty())
            .ok_or("Attachment draft changed; nothing sent")?;
        let (_, writer_launch) = self.attachment_send_witness(slot)?;
        send.authority = slot.draft.authority.clone();
        send.authority_checked = true;
        send.attachments = Some(Box::new(AttachmentSubmission {
            params: AttachmentSendParams {
                draft: slot.draft.clone(),
                writer_launch,
                conversation_generation: self.conversation_generation(&send.id),
                text: send.text.clone(),
                attachments: slot.refs.iter().map(|item| item.id.clone()).collect(),
            },
            attempt: slot.attempt,
        }));
        Ok(())
    }

    pub(super) fn attachment_send_block(&self, send: &Submission) -> Option<&'static str> {
        let Some(bundled) = &send.attachments else {
            return self
                .has_attachment_refs(&send.id)
                .then_some("Send from the original attachment draft; nothing sent");
        };
        let params = &bundled.params;
        if send.mode != SendMode::Auto {
            return Some("Attachments cannot be queued or steered · use Enter when idle");
        }
        if classify_input(&send.text) != ComposerText::Text {
            return Some("Commands cannot carry attachments; draft kept");
        }
        if send.held_review.is_some()
            || params.draft.id != send.id
            || params.draft.authority != send.authority
            || params.text != send.text
            || self.addressed_attachment_chat() != Some(&send.id)
            || self.editor_revision != send.revision
            || self.editor.text() != send.text
            || !self.has_attachment_draft_identity(&params.draft)
        {
            return Some("Attachment draft changed; draft kept");
        }
        let slot = &self.attachments.drafts[&send.id];
        if !slot.refs_match(params) {
            return Some("Attachments changed; draft kept");
        }
        let (row, writer_launch) = match self.attachment_send_witness(slot) {
            Ok(evidence) => evidence,
            Err(reason) => return Some(reason),
        };
        if writer_launch != params.writer_launch
            || self.conversation_generation(&send.id) != params.conversation_generation
            || slot.attempt != bundled.attempt
        {
            return Some("Attachment context changed · check chat and press Enter again");
        }
        if row.held > 0 {
            return Some("Attachments cannot release held input; draft kept");
        }
        if row.status != RunStatus::Idle || !row.queued.is_empty() {
            return Some("Agent is not idle; attachment draft kept");
        }
        None
    }

    /// A positive receipt retires exactly the submitted refs, even across
    /// /new. Never consume text in a newer conversation or a newer edit.
    pub(super) fn clear_accepted_attachment_draft(
        &mut self,
        params: &AttachmentSendParams,
        clear_revision: Option<u64>,
    ) {
        let id = &params.draft.id;
        let Some(slot) = self
            .attachments
            .drafts
            .get_mut(id)
            .filter(|slot| slot.draft == params.draft)
        else {
            return;
        };
        let exact = slot.refs_match(params);
        slot.refs
            .retain(|item| !params.attachments.contains(&item.id));
        if slot.refs.is_empty() {
            self.attachments.drafts.remove(id);
        }
        if exact && let Some(revision) = clear_revision {
            self.clear_sent_draft(id, revision);
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests;
