//! A confirmed lead-chat Send catches up independently of the Desk's frozen
//! selection, manual acknowledgment and auto-advance.

#[cfg(test)]
mod tests;

use demi_protocol::authority::ProjectAuthority;

use super::*;
use crate::app::{DeskWriteResult, Submission};

#[derive(Clone)]
pub(in crate::app) struct SendCatchUp {
    authority: ProjectAuthority,
    epoch: u64,
    through: u32,
    known: Option<ProjectUpdate>,
}

impl App {
    /// Freeze at the keypress, before even a deferred slash lookup or held
    /// prompt review. A later explicit send takes its own snapshot.
    pub(in crate::app) fn send_catch_up(&self, id: &AgentId) -> Option<Box<SendCatchUp>> {
        let authority = self.direct_ready_authority(id)?;
        if &authority.lead_id != id || !self.telemetry_current() {
            return None;
        }
        let known = self
            .project_updates(&authority.director_id)
            .and_then(|mut rows| rows.find(|row| &row.scope.lead_id == id))
            .cloned();
        // The index can be ahead of the feed. Both are pre-send evidence.
        // A later chat/blocked turn is a ceiling, not itself a report.
        let through = self
            .agent_telemetry(id)?
            .last_settled_turn
            .map(|turn| turn.turn)
            .max(known.as_ref().map(|row| row.turn))?;
        Some(Box::new(SendCatchUp {
            authority,
            epoch: self.direct.epoch,
            through,
            known,
        }))
    }

    pub(in crate::app) fn confirm_send_catch_up(&mut self, send: Submission) {
        let (Some(check), Some(fence)) = (send.catch_up, send.authority) else {
            return;
        };
        if send.id != check.authority.lead_id
            || fence.lead_id != send.id
            || fence.revision != check.authority.revision
            || !check.current(self)
        {
            return;
        }
        if check
            .known
            .as_ref()
            .is_some_and(|row| row.turn == check.through)
        {
            self.desk.update.ready.push_back(*check);
        } else {
            // Cold or possibly stale. Use one normal Updates refresh, never a
            // prerequisite for sending or for consuming the Send receipt.
            self.refresh_desk_updates(&check.authority.director_id);
            self.desk.update.checking.push(*check);
        }
    }

    pub(in crate::app) fn take_send_catch_up(&mut self) -> Option<Work> {
        while let Some(check) = self.desk.update.ready.pop_front() {
            // A handler can change during the lookup. Recheck the original
            // authority just before dispatch, not the currently selected chat.
            if self.drain_feed()
                && check.current(self)
                && let Some(row) = check.known
            {
                return Some(Work::CatchUp(AckUpdatesParams {
                    director_id: check.authority.director_id,
                    observed: vec![ObservedUpdate {
                        lead_id: check.authority.lead_id,
                        delivery_id: row.latest,
                    }],
                }));
            }
        }
        None
    }

    pub(in crate::app) fn catch_up_done(
        &mut self,
        params: AckUpdatesParams,
        result: OperationResult<DeskWriteResult>,
    ) {
        // No optimistic removal, draft mutation, navigation or manual advance.
        self.refresh_desk_updates(&params.director_id);
        let error = match result {
            Ok(DeskWriteResult::Acknowledged(ids))
                if matches!((params.observed.as_slice(), ids.as_slice()),
                ([report], [receipt]) if report.lead_id == receipt.lead_id) =>
            {
                return;
            }
            Ok(_) => OperationError::Unconfirmed("Incomplete checkpoint receipt".into()),
            Err(error) => error,
        };
        self.desk_write_error(
            "Report acknowledgment after Send",
            params.director_id,
            error,
            "Check Updates. The message was already accepted.",
        );
    }
}

impl SendCatchUp {
    fn current(&self, app: &App) -> bool {
        app.telemetry_current()
            && self.epoch == app.direct.epoch
            && app.direct_ready_authority(&self.authority.lead_id).as_ref() == Some(&self.authority)
    }
}

impl Updates {
    pub(super) fn resolve_catch_ups(&mut self, root: &AgentId, rows: Option<&[ProjectUpdate]>) {
        // Consume each lookup once, even on failure. A newer report displaces
        // the previous one in the index; only a known older ID can then be used.
        for mut check in self
            .checking
            .extract_if(.., |check| &check.authority.director_id == root)
        {
            let Some(rows) = rows else { continue };
            let previous = check.known.as_ref().map_or(0, |row| row.turn);
            if let Some(row) = rows.iter().find(|row| {
                row.scope.director_id == *root
                    && row.scope.lead_id == check.authority.lead_id
                    && previous < row.turn
                    && row.turn <= check.through
            }) {
                check.known = Some(row.clone());
            }
            if check.known.is_some() {
                self.ready.push_back(check);
            }
        }
    }
}
