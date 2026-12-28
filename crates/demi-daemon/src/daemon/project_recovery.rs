//! Owner-only recovery of a dormant lightweight lead's unsent Human input.
use super::*;
use crate::registry::TxError;
use demi_protocol::agent::AgentRow;
use demi_protocol::authority::ProjectHandler;
use demi_protocol::daemon::InterruptResult;
use demi_protocol::project::ProjectRecoverHeldParams;

#[cfg(test)]
mod tests;

impl Daemon {
    pub(crate) fn owner_row(&self, rec: &AgentRecord) -> Result<AgentRow> {
        let mut row = self.reg.row(rec)?;
        row.last_settled_turn = self.reg.last_settled_turn(&rec.id)?;
        if row
            .project_authority
            .as_ref()
            .is_some_and(|a| a.lead_id == rec.id)
        {
            row.blocked_handoff = self
                .reg
                .blocked_handoff(&rec.id)?
                .filter(|h| !self.deliveries.handling(&h.target));
        }
        // Recreate demotes the original director, but its retained transcript
        // still starts at the same conversation boundary. Never regress a
        // client's generation fence or let that row authorize another reset.
        let conversation = self.reg.conversation(&rec.id)?;
        row.attachment_writer = crate::attachments::writer(self, rec, conversation)
            .ok()
            .flatten();
        if rec.is_root_director() || conversation.generation > 0 {
            row.conversation = Some(conversation);
        }
        if row.lightweight_name_revision.is_none() {
            return Ok(row);
        }
        row.project_repository = self.reg.project_repository(&rec.id)?.map(|r| r.source);
        row.last_held_recovery = self.reg.last_held_recovery(&rec.id)?;
        if row.held != 0
            && row
                .project_authority
                .as_ref()
                .is_some_and(|a| a.handler == ProjectHandler::Owner && a.lead_id == rec.id)
            && self.held_recovery_is_dormant(rec).unwrap_or(false)
        {
            row.held_recovery = self.reg.held_batch_token(&rec.id)?;
        }
        Ok(row)
    }

    fn held_recovery_is_dormant(&self, rec: &AgentRecord) -> Result<bool> {
        Ok(!self.closing()
            && matches!(
                rec.lifecycle,
                Lifecycle::Stopped(_)
                    | Lifecycle::Failed { .. }
                    | Lifecycle::Parked { .. }
                    | Lifecycle::Interrupted { .. }
            )
            && rec.stop_intent.is_none()
            && self.reg.lease(&rec.id)?.is_none()
            && !self.rpc_live(&rec.id)?
            && !self.writer_busy(&rec.id)?)
    }

    /// Only invoked by the target actor (which checks its own process and
    /// stop state), behind the owner socket's authority permit. No Send,
    /// launch, capacity or lease work can be admitted between check and take.
    pub(crate) fn recover_held(
        &self,
        id: &AgentId,
        p: ProjectRecoverHeldParams,
    ) -> std::result::Result<InterruptResult, TxError> {
        let receipt = {
            let _gate = self.admission.lock().unwrap();
            self.require_open()?;
            let rec = self.reg.require_agent(id)?;
            if p.id != *id
                || p.authority.lead_id != *id
                || !self.reg.is_lightweight_lead(id)?
                || !self.reg.authority(id)?.is_some_and(|a| {
                    a.handler == ProjectHandler::Owner
                        && a.lead_id == *id
                        && a.revision == p.authority.revision
                        && rec.parent_id.as_ref() == Some(&a.director_id)
                })
            {
                return Err("held recovery requires the exact owner-held lightweight lead and current authority".into());
            }
            if !self.held_recovery_is_dormant(&rec)? {
                return Err(
                    "held recovery is only available before a writer starts or after it stops"
                        .into(),
                );
            }
            self.reg.recover_human_held(&p)?
        };
        self.publish_row(id);
        Ok(receipt)
    }
}
