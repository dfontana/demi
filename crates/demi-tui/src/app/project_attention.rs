//! Transcript fold controls and the project history-gap cue. Neither tracks progress.
use demi_protocol::ids::AgentId;

use super::{App, Focus, Hydration, InputOwner, Link};

impl App {
    pub(super) fn project_history_incomplete(&self, lead: &AgentId) -> bool {
        self.project_history_gaps.contains(lead)
    }

    pub(super) fn note_project_gap(&mut self, id: &AgentId) {
        if let Some(root) = self.director_root_for(id)
            && self.project_lead_for(&root, id).as_ref() == Some(id)
        {
            self.project_history_gaps.insert(id.clone());
            self.project_layout_only();
            self.dirty = true;
        }
    }

    pub(super) fn can_use_chat_controls(&self) -> bool {
        self.focus == Focus::Transcript && self.chat_controls_visible()
    }

    pub(super) fn chat_controls_visible(&self) -> bool {
        self.visible
            && !self.terminal_blurred
            && self.link.state == Link::Up
            && self.chat_transcript_selected()
            && self.topic_id().is_none()
            && matches!(self.transcript.hydration, Hydration::Ready(_))
            && self.input_owner() == InputOwner::Pane
            && self.popup.pending_picker.is_none()
            && self.popup.deferred_slash.is_none()
    }

    pub(super) fn project_terminal_focus(&mut self, focused: bool) {
        self.terminal_blurred = !focused;
        if !focused {
            self.cancel_chat_intent();
            self.invalidate_desk_paint();
            self.blur_artifacts();
            self.transcript_drag = None;
        }
        self.dirty = true;
    }

    pub(super) fn project_layout_only(&mut self) {
        self.invalidate_chat_paint();
        self.discard_indicator_drag();
        self.discard_indicator_intent();
    }
}

#[cfg(test)]
mod tests;
