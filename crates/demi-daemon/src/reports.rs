//! Project-local negative evidence for lead reports. Quiet by itself never
//! creates a report. The bridge uses this as a preflight; the settling actor
//! checks again before the registry verifies and records the exact result.

use demi_protocol::agent::{Lifecycle, Role, RunStatus};
use demi_protocol::ids::AgentId;
use demi_protocol::project::ReportCheck;

use crate::daemon::Daemon;
use crate::util::Result;

impl Daemon {
    pub(crate) fn report_check(&self, lead: &AgentId, launch: u32) -> Result<Option<ReportCheck>> {
        let Some(authority) = self.reg.authority(lead)?.filter(|a| a.lead_id == *lead) else {
            return Ok(None);
        };
        let agent = self.reg.require_agent(lead)?;
        if agent.role != Role::Worker
            || agent.lifecycle != Lifecycle::Running
            || !self.rpc_live(lead)?
            || !self
                .reg
                .latest_launch(lead)?
                .is_some_and(|l| l.n == launch && l.exit.is_none())
        {
            return Ok(None);
        }
        Ok(Some(ReportCheck {
            authority,
            eligible: self.report_writers_clear(lead)? && self.reg.report_branch_clear(lead)?,
        }))
    }

    fn report_writers_clear(&self, lead: &AgentId) -> Result<bool> {
        for id in self.reg.branch_members(lead)? {
            let rec = self.reg.require_agent(&id)?;
            if rec.stop_intent.is_some()
                || matches!(
                    rec.lifecycle,
                    Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Attached
                )
                || self.reg.has_queued_input(&id)
                || self.reg.lease(&id)?.is_some_and(|lease| lease.active())
            {
                return Ok(false);
            }
            // The lead's current run is the candidate, not competing work.
            // Only its actor can check its pipe and receipt barriers when
            // reducing agent_settled. Do not require a later idle transition.
            if &id == lead {
                continue;
            }
            if rec.lifecycle == Lifecycle::Running {
                if rec.run_status != RunStatus::Idle
                    || !self.existing_handle(&id).is_some_and(|h| {
                        h.rpc_live() && !h.notification_busy() && !h.holds_deliveries()
                    })
                {
                    return Ok(false);
                }
            } else if self.writer_busy(&id)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission::Prompt;
    use crate::agent::Handle;
    use crate::daemon::test_support::{
        director_record, install_handle, question, record, scratch_daemon, settle,
    };
    use demi_protocol::daemon::SendMode;
    use demi_protocol::delivery::TurnStatus;
    use demi_protocol::interaction::CloseOutcome;
    use demi_protocol::meta::Origin;

    #[test]
    fn preflight_excludes_the_finishing_lead_but_checks_its_whole_branch() {
        let (_temp, d) = scratch_daemon();
        let root = director_record("root".into());
        let mut lead = record("lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.lifecycle = Lifecycle::Running;
        lead.run_status = RunStatus::Thinking;
        let mut sibling = lead.clone();
        sibling.id = "sibling".into();
        sibling.name = "sibling".into();
        for agent in [&root, &lead, &sibling] {
            d.reg.insert_agent(agent).unwrap();
        }
        let (writer, _rx) = Handle::stub_live_writer();
        install_handle(&d, lead.id.clone(), writer);
        d.reg.insert_launch(&lead.id, 2).unwrap();
        let eligible = || d.report_check(&lead.id, 2).unwrap().unwrap().eligible;
        assert!(
            eligible(),
            "unrelated project must not delay a childless lead"
        );
        assert!(d.report_check(&lead.id, 1).unwrap().is_none());
        assert!(d.report_check(&root.id, 1).unwrap().is_none());

        let mut child = record("child".into());
        child.parent_id = Some(lead.id.clone());
        child.depth = 2;
        d.reg.insert_agent(&child).unwrap();
        assert!(d.report_check(&child.id, 1).unwrap().is_none());
        for state in [
            Lifecycle::Queued,
            Lifecycle::Attached,
            Lifecycle::Starting,
            Lifecycle::Running,
        ] {
            d.reg.set_lifecycle(&child.id, &state).unwrap();
            assert!(!eligible(), "cannot assume {state:?} is quiet");
        }
        let (writer, _rx) = Handle::stub_live_writer();
        install_handle(&d, child.id.clone(), writer);
        assert!(eligible());
        d.reg.set_status(&child.id, RunStatus::Tool).unwrap();
        assert!(!eligible());
        d.reg.set_status(&child.id, RunStatus::Idle).unwrap();
        let prompt = Prompt {
            files: None,
            text: "later".into(),
            mode: SendMode::FollowUp,
            origin: Origin::Agent,
        };
        d.reg.set_live_compaction_queue(&lead.id, &[prompt]);
        assert!(!eligible());
        d.reg.set_live_compaction_queue(&lead.id, &[]);
        let request = question("review", &child.id, 1);
        d.reg.open_request(&request, 1).unwrap();
        assert!(!eligible());
        d.reg
            .close_request(&request.id, CloseOutcome::Answered)
            .unwrap();
        assert!(eligible());
        settle(&d.reg, &child, 1, TurnStatus::Done, "late mail");
        assert!(!eligible());
        d.reg
            .set_launch_exit(&lead.id, 2, &serde_json::json!({}))
            .unwrap();
        assert!(d.report_check(&lead.id, 2).unwrap().is_none());
    }
}
