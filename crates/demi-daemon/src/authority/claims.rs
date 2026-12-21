//! Authority permits for result claims and request notifications.

use demi_protocol::authority::ProjectHandler;
use demi_protocol::ids::{AgentId, RequestId};

use super::{Action, Coordinator, Permit};
use crate::registry::Registry;
use crate::util::Result;

impl Coordinator {
    /// Pin the relevant branch through the transport receipt, even for an
    /// internal claim. Once a claim contains bytes, a later privacy check
    /// cannot recall a partially written response or a queued native prompt.
    pub(crate) fn admit_delivery(
        &self,
        reg: &Registry,
        recipient: Option<&AgentId>,
        source: &AgentId,
        private_lead: Option<&AgentId>,
        request: Option<&RequestId>,
        push: bool,
    ) -> Result<Permit> {
        let permit = self.admit(reg, recipient, source, Action::Read)?;
        let Some(recipient) = recipient else {
            // The owner's wait does not depend on the current handler.
            return Ok(permit);
        };

        let request_lead = if let Some(request) = request {
            // A notice planned before a switch may now refer to a tagged
            // request. Check under the permit, not when reading route IDs.
            match reg.private_request(request)? {
                Some(lead) => Some(lead),
                None => match reg.authority(source)? {
                    Some(project)
                        if project.handler == ProjectHandler::Owner
                            || reg.protected_work(source)? =>
                    {
                        Some(project.lead_id)
                    }
                    _ => None,
                },
            }
        } else {
            None
        };
        let private_lead = private_lead.or(request_lead.as_ref());
        let active_push = push && reg.protected_work(recipient)?;
        let push_authority = if push && (private_lead.is_some() || active_push) {
            let authority = reg.authority(recipient)?;
            if active_push
                && authority
                    .as_ref()
                    .is_some_and(|project| project.handler == ProjectHandler::Director)
            {
                // A push writes new input. Like shared Send, even public
                // mail must not wake or join an older private turn.
                return Err("the recipient's private work is still finishing".into());
            }
            authority
        } else {
            None
        };
        if let Some(lead) = private_lead {
            if !reg.accepts_private(recipient, lead)? {
                return Err("this delivery belongs to the owner's private work".into());
            }
            // A still-protected native wait can consume a late private
            // result to finish its existing work. Only an Owner-handled
            // branch can start a new turn by pushing private content.
            if push
                && !push_authority.is_some_and(|project| {
                    &project.lead_id == lead && project.handler == ProjectHandler::Owner
                })
            {
                return Err("private work is not pushed after handback".into());
            }
        }
        for lead in permit.leads() {
            if reg.unresolved_bridge_offer(lead, recipient)? {
                return Err("a prior bridge delivery has not been confirmed".into());
            }
        }
        Ok(permit)
    }
}
