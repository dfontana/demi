//! Quiet General changes the projection only. It never edits the normalized
//! transcript, submits input, or touches an owner/parent receipt.
use super::{App, Focus};
use demi_protocol::agent::{AgentRow, Role};

impl App {
    pub(super) fn configure_general(&mut self, agent: &AgentRow) {
        if agent.role == Role::Director && agent.parent_id.is_none() {
            let leads = self
                .agents
                .iter()
                .filter(|row| row.role == Role::Worker && row.parent_id.as_ref() == Some(&agent.id))
                .map(|row| (row.id.clone(), row.name.clone()))
                .collect();
            self.transcript.view.general_scope(Some((
                &agent.id,
                &agent.name,
                leads,
                self.raw_general.contains(&agent.id),
            )));
        } else {
            self.transcript.view.general_scope(None);
        }
    }

    /// Modes belong to the selected root, not the presence of project mail:
    /// a director using tools with no leads is also a useful quiet transcript.
    pub(super) fn general_transcript_selected(&self) -> bool {
        self.selected.as_ref().is_some_and(|id| {
            self.transcript.agent.as_ref() == Some(id)
                && self.agents.iter().any(|row| {
                    &row.id == id && row.role == Role::Director && row.parent_id.is_none()
                })
        })
    }

    pub(super) fn toggle_general(&mut self) {
        let Some(id) = self.selected.as_ref() else {
            return;
        };
        if self.focus != Focus::Transcript || !self.general_transcript_selected() {
            return;
        }
        if !self.raw_general.remove(id) {
            self.raw_general.insert(id.clone());
        }
        self.transcript_drag = None;
        self.dirty = true;
    }
}
