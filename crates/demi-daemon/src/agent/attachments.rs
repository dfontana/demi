use std::sync::Arc;
use std::sync::atomic::Ordering;

use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Idle;
use demi_protocol::agent::{Lifecycle, Role, RunStatus};
use demi_protocol::attachment::AttachmentSendParams;
use demi_protocol::authority::ProjectHandler;
use demi_protocol::daemon::Disposition;
use demi_protocol::delivery::owner_prompt_excerpt;
use demi_protocol::meta::Origin;
use tokio::sync::oneshot;

use super::send::InputPolicy;
use super::{Actor, PendingControl, stdio::Stdio};
use crate::admission::LaunchIntent;
use crate::attachments::{Hub, ProjectOpeningFiles};
use crate::registry::AgentRecord;
use crate::util::Result;

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub enum AttachmentSendError {
    Refused(String),
    Unconfirmed(String),
}

pub(crate) type Reply = oneshot::Sender<std::result::Result<Disposition, AttachmentSendError>>;

pub(super) fn attachment_excerpt(caption: &str) -> String {
    if caption.trim().is_empty() {
        "Attached files".into()
    } else {
        owner_prompt_excerpt(caption)
    }
}

impl Actor {
    // Creation records the original root and owner-held revision 1. A
    // handback and subsequent Take does not revive that opening authority.
    pub(super) fn check_opening_target(
        &self,
        rec: &AgentRecord,
        files: &ProjectOpeningFiles,
    ) -> Result<()> {
        let reg = &self.d.reg;
        let root = &files.files.draft.id;
        if self.id != files.lead_id
            || rec.id != self.id
            || rec.role != Role::Worker
            || rec.depth != 1
            || rec.parent_id.as_ref() != Some(root)
            || rec.spec.parent_id.as_ref() != Some(root)
            || files.files.draft.authority.is_some()
            || !reg.is_lightweight_lead(&self.id)?
            || !reg
                .agent(root)?
                .is_some_and(|a| a.is_root_director() && a.depth == 0)
            || !reg.authority(&self.id)?.is_some_and(|a| {
                a.handler == ProjectHandler::Owner
                    && a.revision == 1
                    && a.lead_id == self.id
                    && &a.director_id == root
            })
            || rec.session_ref != self.d.cfg.harness.new_session(&self.id)
            || reg.last_settled_turn(&self.id)?.is_some()
            || reg.lease(&self.id)?.is_some_and(|lease| lease.active())
            || rec.stop_intent.is_some()
        {
            return Err(
                "Project opening changed; recover the held text and re-attach the files".into(),
            );
        }
        Ok(())
    }

    /// Only the opening launch can resolve the private witnesses. Keep the
    /// caption, not the rendered command, in the actor's unwritten tail.
    pub(super) async fn project_file_prompt(&mut self, intent: &LaunchIntent) -> Result<String> {
        let prompt = intent.prompt.as_ref().ok_or("Missing project opening")?;
        let files = prompt
            .files
            .as_ref()
            .ok_or("Missing project opening files")?;
        let witnesses = files.clone();
        let caption = prompt.text.clone();
        let text = Hub::job(self.d.clone(), move |d| {
            Hub::project_prompt(d, &witnesses, &caption)
        })
        .await?;

        // Recheck after disk I/O, with the same launch permit still held.
        self.d.require_open()?;
        let rec = self.record()?;
        self.check_opening_target(&rec, files)?;
        let reg = &self.d.reg;
        let conversation = reg.conversation(&self.id)?;
        let runtime = self.runtime();
        if self.launch_coordination.is_none()
            || !reg.matches_opening(&self.id, intent)?
            || !self
                .d
                .existing_handle(&self.id)
                .is_some_and(|h| Arc::ptr_eq(&h.rpc_live, &self.rpc_live))
            || conversation.generation != 0
            || crate::attachments::writer(&self.d, &rec, conversation)? != Some(self.launch)
            || reg.owner_decision_pending(&self.id)?
            || reg.has_queued_input(&self.id)
            || runtime.status != RunStatus::Starting
            || !runtime.new_turn_barriers_clear()
            || runtime.writer_in_transition()
            || runtime.receipts.outstanding()
            || runtime.compaction_queued
            || !self.opening_input.is_empty()
            || !self.pending_prompts.is_empty()
            || !self.attachment_writer_ready()
            || !self.codec.as_ref().is_some_and(|driver| {
                driver.idle() == Idle::Confirmed && driver.run_generation() == 0
            })
        {
            return Err("Project opening writer changed or is busy; no files sent".into());
        }
        self.verify_live_session(&rec)?;
        self.d.panels.check_prompt(&self.id, &text)?;
        self.validate_prompt(&text)?;
        // Only the exact batch held at admission may be released. No
        // awaits or other external effects before staging SendIdle.
        reg.take_file_opening(&self.id, intent)?;
        // Running was published while the copies were still held. Retire
        // that count now: the first native receipt can take another turn,
        // and a speculative catalogue read can be waiting behind it.
        self.d.publish_replayed_row(&self.id);
        Ok(text)
    }

    pub(super) async fn send_attachments(&mut self, params: AttachmentSendParams, reply: Reply) {
        let prepared = async {
            self.attachment_idle()?;
            if params.draft.id != self.id {
                return Err("Attachment recipient changed".into());
            }
            let text = params.text.trim_start();
            if text.starts_with('/') || text.starts_with('!') || params.text.len() > 64 * 1024 {
                return Err("Attachments require a plain message of at most 64 KiB".into());
            }
            if params.writer_launch != self.launch {
                return Err("Attachment writer changed; check the draft before sending".into());
            }
            let _admission = crate::attachments::admit(
                &self.d,
                &params.draft,
                self.launch,
                params.conversation_generation,
            )?;
            self.prepare_workspace_for_turn().await?;
            let (params, prompt) = Hub::job(self.d.clone(), move |d| {
                let prompt = Hub::prompt(d, &params)?;
                Ok((params, prompt))
            })
            .await?;
            self.attachment_idle()?;
            self.d.panels.check_prompt(&self.id, &prompt)?;
            self.validate_prompt(&prompt)?;
            let excerpt = attachment_excerpt(&params.text);
            let claim = Hub::job(self.d.clone(), move |d| Hub::claim(d, &params)).await?;
            Ok::<_, String>((prompt, excerpt, claim))
        }
        .await;
        match prepared {
            Err(e) => {
                let _ = reply.send(Err(AttachmentSendError::Refused(e)));
            }
            Ok((text, attachment_prompt_excerpt, claim)) => {
                let _ = self.write_control_in(
                    HarnessCommand::SendIdle {
                        text,
                        origin: Origin::Human,
                        attachment_prompt_excerpt,
                    },
                    PendingControl::AttachmentPrompt(reply, claim),
                    InputPolicy::Direct,
                );
            }
        }
    }

    /// Begin may run during a turn, but not against a retiring pipe even
    /// if the last published row still advertises this launch.
    pub(super) fn attachment_writer_ready(&self) -> bool {
        self.transport_error.is_none()
            && self.codec.is_some()
            && self.rpc_live.load(Ordering::Relaxed)
            && self.conn.as_ref().is_some_and(Stdio::accepts_input)
    }

    fn attachment_idle(&self) -> Result<()> {
        let r = self.runtime();
        let record = self.record()?;
        if !matches!(record.lifecycle, Lifecycle::Running)
            || r.status != RunStatus::Idle
            || !r.ready_for_new_turn()
            || r.writer_in_transition()
            || r.receipts.outstanding()
            || !self.pending_prompts.is_empty()
            || !self.opening_input.is_empty()
            || !self.attachment_writer_ready()
        {
            return Err("Files can only be sent to an idle agent; the draft was not sent".into());
        }
        if self.d.reg.has_queued_input(&self.id) {
            return Err("Agent has queued messages; the draft was not sent".into());
        }
        if r.compaction_queued || !self.d.reg.held_prompts(&self.id)?.is_empty() {
            return Err("Agent has held messages; the draft was not sent".into());
        }
        Ok(())
    }
}
