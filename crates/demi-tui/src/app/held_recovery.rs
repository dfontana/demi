//! Dormant lightweight opening recovery is not live queue dequeue. Choose
//! one path from the current painted chat, then recheck its exact fence.
use std::collections::{BTreeMap, HashMap};

use demi_protocol::agent::{AgentRow, Lifecycle};
use demi_protocol::authority::{AuthorityFence, ProjectHandler};
use demi_protocol::daemon::InterruptResult;
use demi_protocol::ids::AgentId;
use demi_protocol::project::ProjectRecoverHeldParams;

use crate::worker::Work;

use super::message::{RecoveryOrigin, Severity};
use super::{App, DeskRead, Focus, InputOwner, OperationError, OperationResult};

const OPERATION: &str = "Held prompt recovery";

#[derive(Default)]
pub(super) struct HeldRecovery {
    painted: Option<ProjectRecoverHeldParams>,
    // Block a still-painted confirmed marker; retain all uncertain tokens
    // independently so a subsequent batch cannot erase their check IDs.
    confirmed: HashMap<AgentId, String>,
    unconfirmed: BTreeMap<AgentId, BTreeMap<String, RecoveryCheck>>,
    next_check_number: usize,
    pub(super) in_flight: Option<ProjectRecoverHeldParams>,
}

/// A file-bearing batch has no per-message attachment mapping. Keep *all*
/// returned input together, in order, as a read-only copy.
pub(super) fn recovered_input_copy(receipt: InterruptResult) -> String {
    let text = receipt.cleared.join("\n\n");
    let Some(warning) = receipt.held_queue_warning else {
        return text;
    };
    let mut copy = format!(
        "{warning}\n\n\
         Lead chat: Esc to leave Insert.\n\
         Space a r to resume if needed.\n\
         Resume may release other held input.\n\
         Once running: i, then paste or drop.\n\n"
    );
    if text.is_empty() {
        copy.push_str("No caption to recover.");
    } else {
        copy.push_str("Recovered text · drag to copy:\n");
        copy.push_str(&text);
    }
    copy
}

struct RecoveryCheck {
    params: ProjectRecoverHeldParams,
    number: usize,
    checking: bool,
    status: &'static str,
}

impl App {
    pub(super) fn local_held_checks(
        &self,
        lead: &AgentId,
    ) -> impl Iterator<Item = (&ProjectRecoverHeldParams, &'static str, Option<usize>)> {
        let checks = self.held_recovery.unconfirmed.get(lead);
        let multiple = checks.is_some_and(|checks| checks.len() > 1);
        checks
            .into_iter()
            .flat_map(|checks| checks.values())
            .map(move |c| (&c.params, c.status, multiple.then_some(c.number)))
    }

    pub(super) fn has_local_held_check(&self, params: &ProjectRecoverHeldParams) -> bool {
        self.held_recovery
            .unconfirmed
            .get(&params.id)
            .and_then(|checks| checks.get(&params.expected_held_recovery))
            .is_some_and(|check| &check.params == params)
    }

    fn held_check_mut(&mut self, params: &ProjectRecoverHeldParams) -> Option<&mut RecoveryCheck> {
        self.held_recovery
            .unconfirmed
            .get_mut(&params.id)?
            .get_mut(&params.expected_held_recovery)
            .filter(|check| &check.params == params)
    }

    pub(super) fn start_held_status_check(
        &mut self,
        params: ProjectRecoverHeldParams,
        historical: bool,
    ) -> bool {
        if !self.drain_feed() || self.session_snapshot_ready().is_err() {
            self.notice(
                Severity::Warning,
                "Wait for the lead snapshot before checking recovery",
            );
            return false;
        }
        if !self.held_status_overview(&params.id) {
            self.notice(
                Severity::Warning,
                "Lead Overview changed · no recovery check opened",
            );
            return false;
        }
        if historical {
            if self.latest_recovered_input(&params.id) != Some(&params) {
                self.notice(
                    Severity::Warning,
                    "Recovered input changed · select the current row",
                );
                return false;
            }
        } else if !self
            .held_check_mut(&params)
            .is_some_and(|check| !check.checking)
        {
            return false;
        }
        if !self.queue(Work::DeskRead(DeskRead::HeldRecoveryStatus {
            params: params.clone(),
            historical,
        })) {
            return false;
        }
        if let Some(check) = self.held_check_mut(&params) {
            check.checking = true;
            check.status = "Checking exact receipt…";
        }
        true
    }

    pub(super) fn held_recovery_status_done(
        &mut self,
        params: &ProjectRecoverHeldParams,
        historical: bool,
        result: Result<Option<InterruptResult>, String>,
    ) {
        if historical {
            self.show_recovered_input(params, result);
            return;
        }
        let Some(check) = self.held_check_mut(params).filter(|c| c.checking) else {
            return;
        };
        check.checking = false;
        match result {
            Ok(Some(receipt)) => {
                // Settle this exact token before applying the receipt. A later
                // reply cannot add the same recovered input to a draft again.
                let checks = self
                    .held_recovery
                    .unconfirmed
                    .get_mut(&params.id)
                    .expect("known check");
                checks.remove(&params.expected_held_recovery);
                if checks.is_empty() {
                    self.held_recovery.unconfirmed.remove(&params.id);
                }
                self.resolve_held_recovery_issue(&params.id, &params.expected_held_recovery);
                self.apply_recovered_input(params, receipt);
            }
            Ok(None) => {
                check.status = "Still unknown · not retried";
                self.notice(
                    Severity::Warning,
                    "No confirmed recovery receipt · nothing changed",
                );
            }
            Err(error) => {
                check.status = "Check failed · not retried";
                self.notice(
                    Severity::Warning,
                    format!("Could not check held recovery: {error}"),
                );
            }
        }
    }

    pub(super) fn exit_held_recovery_checks(&self) -> Vec<ProjectRecoverHeldParams> {
        self.held_recovery
            .unconfirmed
            .values()
            .flat_map(|checks| checks.values().map(|check| &check.params))
            .chain(self.held_recovery.in_flight.iter())
            .cloned()
            .collect()
    }

    pub(super) fn held_recovery_worker_closed(&mut self) {
        // A vanished read worker did not retry the mutation. Preserve all its checks.
        for check in self
            .held_recovery
            .unconfirmed
            .values_mut()
            .flat_map(|checks| checks.values_mut())
            .filter(|check| check.checking)
        {
            check.checking = false;
            check.status = "Check failed · not retried";
        }
        if let Some(params) = self.held_recovery.in_flight.take() {
            self.recover_held_done(
                params,
                Err(OperationError::Unconfirmed(
                    "Host worker stopped without a recovery receipt".into(),
                )),
            );
        }
    }

    fn apply_recovered_input(
        &mut self,
        params: &ProjectRecoverHeldParams,
        receipt: InterruptResult,
    ) {
        let id = &params.id;
        self.held_recovery
            .confirmed
            .insert(id.clone(), params.expected_held_recovery.clone());
        self.link.lists_due |= self.link.connected;
        if receipt.held_queue_warning.is_some() {
            // Project recovery signals omitted files, not a compaction
            // failure. Never place their caption under a held Enter.
            let detail = format!(
                "Recovered input for {}\nDraft unchanged.\n\n{}",
                self.agent_name(id),
                recovered_input_copy(receipt)
            );
            if self.held_status_overview(id) || self.viewing_recovery_chat(id) {
                self.notice_detail(Severity::Warning, "Read-only · not sent".into(), detail);
                self.message.open();
            } else {
                // A late receipt must not take over another task. Keep this
                // exact copy even if a newer recovery replaces the Overview row.
                self.operation_issue(
                    RecoveryOrigin::Mutation(OPERATION, id.clone()),
                    Severity::Warning,
                    "Not sent · read-only in Issues",
                    format!("{detail}\n\nLead ID: {id}"),
                );
            }
        } else if let Some(count) = self.queue_receipt(id, OPERATION, receipt) {
            self.notice(
                Severity::Info,
                format!(
                    "{count} held message(s) returned to {}’s draft",
                    self.agent_name(id)
                ),
            );
        }
    }

    fn viewing_recovery_chat(&self, id: &AgentId) -> bool {
        self.input_owner() == InputOwner::Pane
            && matches!(self.focus, Focus::Input | Focus::Transcript)
            && self.selected.as_ref() == Some(id)
            && self.topic_id().is_none()
    }

    fn recover_held_evidence(&self, id: &AgentId) -> Option<ProjectRecoverHeldParams> {
        if !self.viewing_recovery_chat(id) || !self.telemetry_current() {
            return None;
        }
        let row = self.agent_telemetry(id)?;
        if !has_dormant_lifecycle(row) || row.held == 0 {
            return None;
        }
        let marker = row.held_recovery.as_ref()?;
        let authority = self.direct_ready_authority(id)?;
        if &authority.lead_id != id
            || authority.handler != ProjectHandler::Owner
            || self.held_recovery.confirmed.get(id) == Some(marker)
            || self
                .held_recovery
                .unconfirmed
                .get(id)
                .is_some_and(|tokens| tokens.contains_key(marker))
        {
            return None;
        }
        Some(ProjectRecoverHeldParams {
            id: id.clone(),
            authority: AuthorityFence {
                lead_id: id.clone(),
                revision: authority.revision,
            },
            expected_held_recovery: marker.clone(),
        })
    }

    pub(super) fn clear_recover_held_paint(&mut self) {
        self.held_recovery.painted = None;
    }

    pub(super) fn paint_recover_held(&mut self, id: &AgentId) {
        self.held_recovery.painted = self.recover_held_evidence(id);
    }

    pub(super) fn show_recover_held_hint(&self, id: &AgentId) -> bool {
        self.recover_held_evidence(id).is_some()
    }

    /// Returns true when this key belongs to the project path, even on drift
    /// or refusal. The caller must not fall through to the native queue path.
    pub(super) fn route_recover_held(&mut self, id: &AgentId) -> bool {
        // Keep even a painted intent for the previous selection: the new
        // selection is not a license to fall through to its native queue.
        let painted = self.held_recovery.painted.clone();
        let dormant = self
            .agents
            .iter()
            .any(|row| &row.id == id && row.held_recovery.is_some());
        if painted.is_none() && !dormant {
            return false;
        }
        if !self.drain_feed() || painted.is_none() || self.recover_held_evidence(id) != painted {
            self.notice(
                Severity::Warning,
                "No current held recovery · nothing taken back",
            );
        } else if let Some(params) = painted {
            self.queue(Work::RecoverHeld(params));
        }
        true
    }

    // Conversely, a live queue intent may not turn into an attempt to
    // dequeue dormant held input if the writer stops before dispatch.
    pub(super) fn native_dequeue_dispatchable(&mut self, id: &AgentId) -> bool {
        self.drain_feed()
            && self.telemetry_current()
            && self.agent_telemetry(id).is_some_and(|row| {
                row.held_recovery.is_none() && row.lifecycle == Lifecycle::Running
            })
    }

    pub(super) fn recover_held_dispatchable(&mut self, params: &ProjectRecoverHeldParams) -> bool {
        self.drain_feed() && self.recover_held_evidence(&params.id).as_ref() == Some(params)
    }

    pub(super) fn recover_held_done(
        &mut self,
        params: ProjectRecoverHeldParams,
        result: OperationResult<InterruptResult>,
    ) {
        if self.held_recovery.in_flight.as_ref() == Some(&params) {
            self.held_recovery.in_flight = None;
        }
        self.clear_mutation_progress();
        match result {
            Ok(receipt) => self.apply_recovered_input(&params, receipt),
            Err(OperationError::Unconfirmed(detail)) => {
                let name = self.agent_name(&params.id);
                let id = params.id.clone();
                let marker = params.expected_held_recovery.clone();
                self.held_recovery.next_check_number += 1;
                let number = self.held_recovery.next_check_number;
                self.held_recovery
                    .unconfirmed
                    .entry(id.clone())
                    .or_default()
                    .insert(
                        marker.clone(),
                        RecoveryCheck {
                            params,
                            number,
                            checking: false,
                            status: "No confirmed reply · read-only check",
                        },
                    );
                self.link.lists_due |= self.link.connected;
                self.recovery(RecoveryOrigin::HeldRecovery(id.clone(), marker.clone()), Severity::Error, format!("Held recovery #{number} not confirmed for {name}"), format!("{detail}\n\nCheck #{number}\nLead ID: {id}\nHeld batch: {marker}\n\nIn the exact lead’s Overview, select Check held recovery. That check does not take input again."));
            }
            Err(error) => {
                self.mutation_error(OPERATION, params.id, error, "No held input was taken back.")
            }
        }
    }
}

fn has_dormant_lifecycle(row: &AgentRow) -> bool {
    matches!(
        row.lifecycle,
        Lifecycle::Stopped(_)
            | Lifecycle::Failed { .. }
            | Lifecycle::Parked { .. }
            | Lifecycle::Interrupted { .. }
    )
}
