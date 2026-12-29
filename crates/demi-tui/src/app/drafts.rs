//! Exact draft addresses and the ordinary chat stash.

use std::collections::hash_map::Entry;

use demi_protocol::ids::AgentId;

use super::{App, Submission, message::Severity};
use crate::editor::StashedPrompt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DraftScope {
    Chat(AgentId),
    NewProject(AgentId),
}

impl DraftScope {
    pub(super) fn writer(&self) -> Option<&AgentId> {
        match self {
            Self::Chat(id) => Some(id),
            Self::NewProject(_) => None,
        }
    }
}

impl App {
    /// The selected chat is the writer only when the Desk is closed.
    pub(super) fn live_composer_address(&self) -> Option<DraftScope> {
        if self.desk_is_open() {
            return None;
        }
        self.selected.clone().map(DraftScope::Chat)
    }

    /// The editor can still belong to the previous recipient before rebind.
    pub(super) fn current_prompt_scope(&self) -> Option<DraftScope> {
        self.editor_agent.clone().map(DraftScope::Chat)
    }

    pub(super) fn current_prompt_stash(&self) -> Option<&StashedPrompt> {
        self.prompt_stashes.get(self.editor_agent.as_ref()?)
    }

    pub(super) fn has_current_stash(&self) -> bool {
        self.current_prompt_stash().is_some()
    }

    pub(super) fn stash_current_prompt(&mut self) {
        let same_draft = |send: &Submission| {
            self.editor_agent.as_ref() == Some(&send.id)
                && self.editor_revision == send.revision
                && send
                    .command_scope
                    .as_ref()
                    .is_none_or(|scope| self.current_prompt_scope().as_ref() == Some(scope))
        };
        if self.current_draft_send_pending()
            || self.popup.deferred_slash.as_ref().is_some_and(same_draft)
        {
            self.notice(
                Severity::Info,
                "Check this exact draft’s send outcome before stashing",
            );
            return;
        }
        let Some(id) = self.editor_agent.clone() else {
            return;
        };
        if self.has_attachment_refs(&id) {
            self.notice(
                Severity::Warning,
                "Remove attachments before stashing or restoring this draft",
            );
            return;
        }
        self.forget_empty_attachment_draft(&id);
        match self.prompt_stashes.entry(id) {
            Entry::Occupied(slot) if self.editor.text().is_empty() => {
                self.editor.restore_prompt(slot.remove());
            }
            Entry::Occupied(_) => {
                self.notice(
                    Severity::Warning,
                    "Both drafts kept · restore into an empty editor",
                );
                return;
            }
            Entry::Vacant(slot) => {
                let Some(prompt) = self.editor.stash_prompt() else {
                    self.notice(Severity::Info, "Nothing to stash");
                    return;
                };
                slot.insert(prompt);
            }
        }
        self.editor_revision += 1;
        self.history_pos = None;
        self.reset_popup_choice();
        self.notice(
            Severity::Info,
            if self.editor.text().is_empty() {
                "Draft stashed"
            } else {
                "Draft restored"
            },
        );
    }
}
