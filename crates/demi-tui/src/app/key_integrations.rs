//! Route context-checked leader actions to the exact view or review owner.
use super::App;
use super::help::{AgentAction, LeaderAction};
use super::host::{HostAction, TreeOperation};
use super::operations::{AgentOperation, AgentPlan};
use super::tree_ops::{TreeJob, TreeScope};
use demi_protocol::{
    agent::{HarnessId, Lifecycle, Role},
    ids::AgentId,
    interaction::InteractionRequest,
};

#[derive(PartialEq, Eq)]
pub(super) enum SessionPlan {
    Agent(AgentPlan),
    Tree(TreeJob),
}

impl App {
    pub(super) fn key_agent_label(&self, id: &AgentId, width: usize) -> String {
        self.agent_label(id, width)
    }

    pub(super) fn key_desk_is_open(&self) -> bool {
        self.desk_is_open()
    }

    pub(super) fn key_desk_topic_entry_active(&self) -> bool {
        self.desk_topic_entry_active()
    }

    pub(super) fn key_leave_project_command_target(&mut self) {
        self.leave_project_command_target();
    }

    pub(super) fn key_desk_scope(&self) -> Option<(String, String)> {
        self.desk_leader_scope()
    }

    fn key_unrooted_target(&self) -> Option<AgentId> {
        if self.desk_is_open()
            || self.has_explicit_command_target()
            || self.desk_root().is_some()
            || !self.has_addressed_chat()
        {
            return None;
        }
        let selected = self.selected.as_ref()?;
        self.agents
            .iter()
            .find(|row| &row.id == selected && row.role == Role::Worker)
            .map(|row| row.id.clone())
    }

    pub(super) fn key_project_target(&self) -> Option<AgentId> {
        self.desk_project_target()
            .or_else(|| self.key_unrooted_target())
    }

    pub(super) fn key_workspace_target(&self) -> Option<AgentId> {
        self.desk_implementation_target()
            .or_else(|| self.key_project_target())
    }

    fn key_workspace_details_target(&self) -> Option<AgentId> {
        let target = self.key_workspace_target()?;
        let row = self.agent_telemetry(&target)?;
        // This reader can show an ordinary cwd without workspace ownership.
        // External review checks actual workspace provenance separately.
        (row.role == Role::Worker).then_some(target)
    }

    pub(super) fn key_direct_scope(&self) -> Option<(String, String)> {
        self.direct_leader_scope()
    }

    pub(super) fn key_project_handler_label(&self, lead: &AgentId) -> Option<&'static str> {
        self.direct_handler_label(lead)
    }

    pub(super) fn key_project_status_label(&self) -> Option<&'static str> {
        self.direct_status_command()
    }

    pub(super) fn key_update_count(&self) -> Option<usize> {
        self.desk_update_count()
    }

    pub(super) fn key_inbox_uses_space(&self) -> bool {
        self.inbox_selection_uses_space()
    }

    pub(super) fn key_inbox_request(&self) -> Option<&InteractionRequest> {
        self.inbox_actionable_request()
    }

    pub(super) fn key_open_project_target(&mut self) {
        self.open_project_command_target();
    }

    pub(super) fn key_integrated_action_available(&self, action: LeaderAction) -> bool {
        use LeaderAction as A;
        match action {
            A::Desk => self.has_projects_control(),
            A::Updates => self.desk_root().is_some(),
            A::NewTopic => self.link.connected && self.desk_project_target().is_some(),
            A::CheckHandler => self.key_project_status_label().is_some(),
            A::LookAtLead => self.desk_project_target().is_some(),
            A::Identity | A::Active => self.chat_detail_available(),
            A::Workspace => self.key_workspace_details_target().is_some(),
            _ => unreachable!("not an integrated leader action"),
        }
    }

    pub(super) fn key_chat_controls_visible(&self) -> bool {
        self.popup_chat_available()
    }

    pub(super) fn key_mcp_available(&self) -> bool {
        self.live_composer_address().is_some_and(|scope| {
            self.agents.iter().any(|row| {
                Some(&row.id) == scope.writer()
                    && row.harness == HarnessId::Pi
                    && row.lifecycle == Lifecycle::Running
            })
        })
    }

    pub(super) fn key_open_mcp(&mut self) {
        self.open_mcp_manager();
    }

    pub(super) fn key_board_target(&self) -> Option<AgentId> {
        if self.desk_is_open() {
            self.desk_project_target()
        } else if self.has_addressed_chat() {
            self.selected.clone()
        } else {
            None
        }
    }

    pub(super) fn key_open_agent_board(&mut self) {
        if let Some(id) = self.key_board_target() {
            self.open_project_board(&id);
        }
    }

    pub(super) fn key_open_repo_boards(&mut self) {
        self.open_repo_boards();
    }

    pub(super) fn key_artifacts_target(&self) -> Option<AgentId> {
        if self.has_explicit_command_target() {
            return self
                .desk_general_command_target()
                .or_else(|| self.desk_project_target());
        }
        if self.desk_is_open() || self.topic_id().is_some() {
            return self.desk_project_target();
        }
        // From a chat, the artifact subtree begins at the exact addressed
        // worker, including nested and standalone workers. A director root is
        // routed separately to its own General catalog by the reader action.
        self.has_addressed_chat()
            .then(|| self.selected.clone())
            .flatten()
    }

    pub(super) fn key_general_artifacts_target(&self) -> Option<AgentId> {
        let target = self.key_artifacts_target()?;
        let row = self.agents.iter().find(|row| row.id == target)?;
        (row.role == Role::Director && self.director_root_for(&target).as_ref() == Some(&target))
            .then_some(target)
    }

    pub(super) fn key_project_reader_available(&self, action: LeaderAction) -> bool {
        match action {
            LeaderAction::Review => self
                .key_workspace_target()
                .and_then(|id| self.review_workspace(&id))
                .is_some(),
            LeaderAction::Artifacts => self.key_artifacts_target().is_some(),
            _ => unreachable!("not a project reader"),
        }
    }

    pub(super) fn key_project_reader(&mut self, action: LeaderAction) -> Option<HostAction> {
        match action {
            LeaderAction::Review => {
                let id = self.key_workspace_target()?;
                self.open_project_external_review(&id)
            }
            LeaderAction::Artifacts => {
                if let Some(id) = self.key_general_artifacts_target() {
                    self.open_general_artifacts(&id);
                } else if let Some(id) = self.key_artifacts_target() {
                    self.open_project_artifacts(&id);
                }
                None
            }
            _ => unreachable!("not a project reader"),
        }
    }

    pub(super) fn key_agent_action_available(&self, operation: AgentAction) -> bool {
        let Some(row) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|row| &row.id == id))
        else {
            return false;
        };
        let agent_operation = match operation {
            AgentAction::Park => return self.tree_skip_reason(TreeOperation::Park, row).is_none(),
            AgentAction::Compact => {
                return self.tree_skip_reason(TreeOperation::Compact, row).is_none();
            }
            AgentAction::Wake => {
                return self.tree_skip_reason(TreeOperation::Unpark, row).is_none();
            }
            // The exact Delete action owns its refusal and guidance when a
            // current row is ineligible; it cannot open an acceptance sheet.
            AgentAction::Delete => return true,
            AgentAction::Attach => AgentOperation::Attach,
            AgentAction::Interrupt => AgentOperation::Interrupt,
            AgentAction::Kill => AgentOperation::Kill,
            AgentAction::Resume => AgentOperation::Resume,
        };
        self.agent_plan(agent_operation, false).is_ok()
    }

    pub(super) fn session_plan(&self, action: LeaderAction) -> Option<Result<SessionPlan, String>> {
        use AgentAction as A;
        let (tree, scope) = match action {
            LeaderAction::Tree(op) => (op, TreeScope::Subtree),
            LeaderAction::Agent(A::Park) => (TreeOperation::Park, TreeScope::Selected),
            LeaderAction::Agent(A::Wake) => (TreeOperation::Unpark, TreeScope::Selected),
            LeaderAction::Agent(A::Compact) => (TreeOperation::Compact, TreeScope::Selected),
            LeaderAction::Agent(action @ (A::Attach | A::Interrupt | A::Resume | A::Kill)) => {
                let operation = match action {
                    A::Attach => AgentOperation::Attach,
                    A::Resume => AgentOperation::Resume,
                    A::Interrupt => AgentOperation::Interrupt,
                    A::Kill => AgentOperation::Kill,
                    _ => unreachable!(),
                };
                return Some(self.agent_plan(operation, false).map(SessionPlan::Agent));
            }
            _ => return None,
        };
        Some(
            self.tree_job(tree, scope)
                .map(SessionPlan::Tree)
                .map_err(String::from),
        )
    }

    pub(super) fn invoke_session_plan(&mut self, plan: Result<SessionPlan, String>) {
        match plan {
            Ok(SessionPlan::Agent(plan)) => self.invoke_agent_plan(plan),
            Ok(SessionPlan::Tree(plan)) => self.invoke_tree_job(plan),
            Err(reason) => self.notice(super::message::Severity::Warning, reason),
        }
    }

    pub(super) fn key_integrated_action(&mut self, action: LeaderAction) {
        use LeaderAction as A;
        match action {
            A::Desk => self.open_project_desk(),
            A::Updates => self.open_project_updates(),
            A::LookAtLead => self.look_at_project_lead(),
            A::NewTopic => self.new_project_topic(),
            A::CheckHandler => self.open_direct_details(),
            A::Identity => self.open_identity_usage(),
            A::Active => self.open_active_tree(),
            A::Workspace => {
                if let Some(target) = self.key_workspace_details_target() {
                    self.open_workspace_identity(&target);
                }
            }
            _ => unreachable!("not an integrated leader action"),
        }
    }
}
