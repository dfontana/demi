//! Project navigation. A row's identity is never the active chat recipient.
//!
//! Looking, selecting, filtering and acknowledging progress do not write
//! transcript folds or project receipts. Actual mutations cross their own
//! command paths and are never inferred from a highlight.
use std::collections::HashSet;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEventKind};
use demi_protocol::agent::{AgentRow, Lifecycle, Role};
use demi_protocol::ids::{AgentId, DeliveryId, RequestId};
use demi_protocol::interaction::InteractionRequest;
use demi_protocol::topics::AckUpdatesParams;
use demi_render::theme;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::board::safe_inline;
use super::feedback_layout::take_rows;
use super::host::{DeskWrite, DeskWriteResult};
use super::inbox::{compact_tail, request_message};
use super::message::RecoveryOrigin;
use super::message::Severity;
use super::operations::ReviewAccept;
use super::{
    App, Focus, InputOwner, OperationError, OperationResult, ReviewDisarmed, scroll_into_view,
};
use crate::worker::Work;

mod project_start;
#[cfg(test)]
mod project_tests;
#[cfg(test)]
mod tests;
mod topics;
mod updates;

use demi_protocol::authority::{ProjectAuthority, ProjectHandler};

pub(super) const ASIDE_ACCEPT: ReviewAccept = ReviewAccept::Letter('s', "set aside");
pub(super) use topics::DraftScope;
use topics::TopicId;
use updates::AckKind;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Page {
    Projects,
    Overview(AgentId),
    Updates,
    Progress(AgentId, DeliveryId),
    Aside,
    ConfirmAside {
        plan: AsidePlan,
        disarmed: Option<ReviewDisarmed>,
    },
    ChooseCommand,
    NewTopic(AgentId),
    RenameTopic(TopicId, String),
    NewProject,
    RenameProject(AgentId, u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RowId {
    General(AgentId),
    Lead(AgentId),
    Chat(AgentId),
    FirstPrompt(AgentId),
    HeldRecovery(demi_protocol::project::ProjectRecoverHeldParams, bool),
    Aside,
    Topic(TopicId),
    Decision(RequestId),
    Progress(AgentId, DeliveryId),
}

struct Row {
    id: RowId,
    title: String,
    right: String,
    subtitle: String,
    detail: String,
}

impl Row {
    fn new(
        id: RowId,
        title: impl Into<String>,
        right: impl Into<String>,
        subtitle: impl Into<String>,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            right: right.into(),
            subtitle: subtitle.into(),
            detail: String::new(),
        }
    }

    fn with_detail(mut self, detail: String) -> Self {
        self.detail = detail;
        self
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Hit {
    area: Rect,
    action: Action,
}

#[derive(Clone, PartialEq, Eq)]
enum Action {
    Row(RowId),
    Back,
    Lead(AgentId),
    Handoff(AgentId, HandoffAction),
    NewTopic(AgentId),
    Updates,
    Acknowledge(AckKind, AckUpdatesParams),
    ConfirmAside(AsidePlan),
    NewProject(AgentId),
    ProjectPrompt(project_start::PromptAction),
    DoneProjectPrompt(project_start::PromptAction),
    RenameProject(AgentId, AgentId, u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AsidePlan {
    authority: ProjectAuthority,
    label: String,
}

#[derive(Clone, PartialEq, Eq)]
enum HandoffAction {
    Take(ProjectAuthority),
    Return(ProjectAuthority),
    Inspect,
}

impl HandoffAction {
    fn label(&self) -> &'static str {
        match self {
            Self::Take(_) => "d direct",
            Self::Return(_) => "h Hand back",
            Self::Inspect => "d handler",
        }
    }
}

#[derive(Default)]
pub(super) struct Desk {
    root: Option<AgentId>,
    pages: Vec<(Page, Option<RowId>)>,
    return_focus: Option<Focus>,
    chosen_for_command: Option<(AgentId, AgentId)>,
    expanded: HashSet<AgentId>,
    aside: HashSet<AgentId>,
    scroll: usize,
    selection_visible: bool,
    hits: Vec<Hit>,
    press: Option<Hit>,
    pane: Rect,
    update: updates::Updates,
    topics: topics::Topics,
    lightweight: project_start::Projects,
    recovery_reader: Option<demi_protocol::project::ProjectRecoverHeldParams>,
}

impl Desk {
    fn page(&self) -> Option<&Page> {
        self.pages.last().map(|(page, _)| page)
    }
    fn selected(&self) -> Option<&RowId> {
        self.pages.last().and_then(|(_, row)| row.as_ref())
    }

    fn reset_render(&mut self) {
        self.recovery_reader = None;
        self.scroll = 0;
        self.hits.clear();
        self.press = None;
        self.selection_visible = false;
        self.update.cancel_advance();
    }

    fn select(&mut self, id: Option<RowId>) {
        if self.selected() != id.as_ref() {
            self.recovery_reader = None;
        }
        if let Some((_, row)) = self.pages.last_mut() {
            *row = id;
        }
        self.selection_visible = false;
        self.hits.clear();
        self.press = None;
        self.update.cancel_advance();
    }
}

impl App {
    pub(super) fn desk_work(&mut self) -> Option<Work> {
        self.desk_topic_work().or_else(|| self.desk_update_work())
    }

    pub(super) fn desk_write_done(
        &mut self,
        request: DeskWrite,
        result: OperationResult<DeskWriteResult>,
    ) {
        self.clear_mutation_progress();
        match request {
            DeskWrite::Acknowledge(params) => self.desk_ack_done(
                params,
                result.and_then(|result| match result {
                    DeskWriteResult::Acknowledged(ids) => Ok(ids),
                    _ => Err(OperationError::Unconfirmed(
                        "Wrong checkpoint receipt".into(),
                    )),
                }),
            ),
            DeskWrite::RenameProject(params) => self.project_rename_done(params, result),
            DeskWrite::Create(params) => self.desk_topic_created(
                params,
                result.and_then(|result| match result {
                    DeskWriteResult::Created(topic) => Ok(topic),
                    _ => Err(OperationError::Unconfirmed(
                        "Wrong discussion creation receipt".into(),
                    )),
                }),
            ),
            DeskWrite::RenameTopic(params) => {
                self.complete_topic_edit(
                    topics::TopicEdit(params),
                    result.and_then(|result| match result {
                        DeskWriteResult::DirectorTopic(topic) => Ok(topic),
                        _ => Err(OperationError::Unconfirmed(
                            "Wrong topic change receipt".into(),
                        )),
                    }),
                );
            }
        }
    }

    fn desk_write_error(
        &mut self,
        what: &'static str,
        id: AgentId,
        error: OperationError,
        next: &str,
    ) {
        match error {
            OperationError::Unconfirmed(error) => self.recovery(
                RecoveryOrigin::Mutation(what, id),
                Severity::Error,
                format!("{what} not confirmed"),
                format!("{error}. {next} No automatic retry."),
            ),
            OperationError::Refused(error) => {
                self.notice(Severity::Warning, format!("{what} refused: {error}"))
            }
            OperationError::NotAttempted(error) => {
                self.notice(Severity::Warning, format!("{what} not attempted: {error}"))
            }
        }
    }

    pub(super) fn desk_agent_changed(&mut self) {
        if self.desk.root != self.desk_root() && self.desk.page().is_some() {
            // A real selection change wins over the previous suspended pane.
            self.desk.return_focus = None;
            self.close_desk();
        }
        if self.active_topic().is_none() {
            self.clear_active_topic();
        }
        self.leave_project_command_target();
    }

    pub(super) fn invalidate_desk_paint(&mut self) {
        self.desk.selection_visible = false;
        self.desk.hits.clear();
        self.desk.press = None;
        self.dirty = true;
    }

    pub(super) fn desk_root(&self) -> Option<AgentId> {
        self.selected
            .as_ref()
            .and_then(|id| self.director_root_for(id))
    }

    fn desk_row_agent(&self, id: &AgentId) -> Option<&AgentRow> {
        self.agents.iter().find(|row| &row.id == id)
    }

    pub(super) fn project_lead_for(&self, root: &AgentId, agent: &AgentId) -> Option<AgentId> {
        let mut id = agent;
        for _ in &self.agents {
            let row = self.desk_row_agent(id)?;
            let parent = row.parent_id.as_ref()?;
            if parent == root {
                return (row.role == Role::Worker
                    && self.director_root_for(id).as_ref() == Some(root))
                .then(|| id.clone());
            }
            id = parent;
        }
        None
    }

    pub(super) fn project_accepts_director_discussion(&self, lead: &AgentId) -> bool {
        self.desk_row_agent(lead)
            .is_some_and(|row| row.lightweight_name_revision.is_none())
    }

    pub(super) fn lightweight_overview(&self) -> bool {
        self.desk_is_open()
            && matches!(self.desk.page(), Some(Page::Overview(lead)) if !self.project_accepts_director_discussion(lead))
    }

    fn desk_verified_lead(&self, root: &AgentId, lead: &AgentId) -> bool {
        self.project_lead_for(root, lead).as_ref() == Some(lead)
    }

    pub(super) fn desk_is_open(&self) -> bool {
        self.desk.page().is_some()
            && self.desk.root == self.desk_root()
            && !matches!(self.focus, Focus::Inbox | Focus::Board | Focus::Artifacts)
    }

    pub(super) fn desk_topic_entry_active(&self) -> bool {
        self.desk_is_open()
            && matches!(
                self.desk.page(),
                Some(Page::NewTopic(_) | Page::RenameTopic(_, _))
            )
    }

    fn desk_context_target(&self) -> Option<AgentId> {
        let root = self.desk_root()?;
        let lead = if self.desk_is_open() {
            match self.desk.page()? {
                Page::Overview(lead) | Page::NewTopic(lead) | Page::Progress(lead, _) => {
                    lead.clone()
                }
                Page::ConfirmAside { plan, .. } => plan.authority.lead_id.clone(),
                Page::ChooseCommand
                | Page::RenameTopic(_, _)
                | Page::NewProject
                | Page::RenameProject(..) => return None,
                _ => match self.desk.selected()? {
                    RowId::Lead(lead) | RowId::Progress(lead, _) => lead.clone(),
                    RowId::Chat(agent) => self.project_lead_for(&root, agent)?,
                    RowId::Decision(request) => {
                        let row = self.inbox.requests.iter().find(|r| &r.id == request)?;
                        self.project_lead_for(&root, &row.agent_id)?
                    }
                    _ => return None,
                },
            }
        } else if let Some((chosen_root, lead)) = &self.desk.chosen_for_command
            && chosen_root == &root
        {
            lead.clone()
        } else if let Some(topic) = self.active_topic() {
            topic.lead.clone()?
        } else {
            self.project_lead_for(&root, self.selected.as_ref()?)?
        };
        self.desk_verified_lead(&root, &lead).then_some(lead)
    }

    pub(super) fn desk_project_target(&self) -> Option<AgentId> {
        self.desk_context_target()
    }

    pub(super) fn has_explicit_project_scope(&self) -> bool {
        self.desk.chosen_for_command.is_some()
    }

    pub(super) fn desk_location_label(&self) -> Option<String> {
        if let Some(topic) = self.active_topic() {
            return Some(topic.lead.as_ref().map_or_else(
                || topic.subject.clone(),
                |lead| format!("{} / {}", self.agent_name(lead), topic.subject),
            ));
        }
        match self.desk.page().filter(|_| self.desk_is_open())? {
            Page::Projects => Some("Project desk".into()),
            Page::Overview(lead) | Page::NewTopic(lead) | Page::Progress(lead, _) => {
                Some(self.agent_name(lead))
            }
            Page::Updates => Some("Updates".into()),
            Page::Aside | Page::ConfirmAside { .. } => Some("Set aside".into()),
            Page::ChooseCommand => Some("Choose project".into()),
            Page::RenameTopic(_, _) => Some("Rename topic".into()),
            Page::NewProject => Some("New project".into()),
            Page::RenameProject(..) => Some("Rename project".into()),
        }
    }

    pub(super) fn desk_leader_scope(&self) -> Option<(String, String)> {
        let lead = self.desk_context_target()?;
        let root = self.desk_root()?;
        let authority = self.desk_authority_token(&lead);
        let token = format!(
            "{}:{}:{}:{:?}:{:?}",
            root,
            lead,
            authority,
            self.desk.page(),
            self.topic_id()
        );
        Some((token, self.agent_name(&lead)))
    }

    fn desk_open(&mut self, page: Page, selected: Option<RowId>, nested: bool) {
        if self.panels.active()
            || self.popup.pending_picker.is_some()
            || self.popup.deferred_slash.is_some()
        {
            return;
        }
        let root = self.desk_root();
        if !nested || self.desk.root != root || !self.desk_is_open() {
            self.leave_project_prompt_page();
            let previous = self.desk.return_focus.unwrap_or(self.focus);
            self.desk.pages.clear();
            self.desk.return_focus = Some(previous);
        }
        self.desk.root = root;
        self.desk.pages.push((page, selected));
        self.desk.reset_render();
        self.project_layout_only();
        self.cancel_chat_intent();
        self.transcript_drag = None;
        self.clear_leader();
        // Retain the bound editor exactly as-is, including mode and caret.
        self.focus = Focus::Transcript;
        self.dirty = true;
    }

    pub(super) fn open_project_desk(&mut self) {
        let root = self.desk_root();
        if let Some(root) = &root {
            self.refresh_desk_updates(root);
            self.load_director_topics(root);
        }
        let row = self
            .desk_context_target()
            .map(RowId::Lead)
            .or_else(|| root.map(RowId::General));
        self.desk.chosen_for_command = None;
        self.desk_open(Page::Projects, row, false);
    }

    pub(super) fn open_project_command_target(&mut self) {
        if self.desk_root().is_none() {
            return;
        }
        self.desk.chosen_for_command = None;
        self.desk_open(Page::ChooseCommand, None, true);
    }

    fn open_project_overview(&mut self, lead: AgentId) {
        self.load_desk_topics(&lead);
        self.desk_open(Page::Overview(lead), None, true);
    }

    pub(super) fn open_project_updates(&mut self) {
        let Some(root) = self.desk_root() else {
            self.notice(Severity::Info, "Select a director to see project updates");
            return;
        };
        self.refresh_desk_updates(&root);
        self.desk_open(Page::Updates, None, true);
    }

    pub(super) fn open_project_set_aside(&mut self) {
        self.desk_open(Page::Aside, None, true);
    }

    fn desk_aside_plan(&self, lead: &AgentId) -> Option<AsidePlan> {
        self.session_snapshot_ready().ok()?;
        let root = self.desk_root()?;
        let authority = self.direct_ready_authority(lead)?;
        (authority.handler == ProjectHandler::Director
            && authority.director_id == root
            && self.desk_verified_lead(&root, lead))
        .then(|| AsidePlan {
            authority,
            label: self.operation_label(lead, 24),
        })
    }

    pub(super) fn set_aside_project(&mut self) {
        let Some(lead) = self.desk_context_target() else {
            return;
        };
        if let Some(plan) = self.desk_aside_plan(&lead) {
            self.desk_open(
                Page::ConfirmAside {
                    plan,
                    disarmed: None,
                },
                None,
                true,
            );
        } else {
            self.notice(Severity::Info, "A project stays on the Desk until its handler is confirmed and it has been handed back");
        }
    }

    pub(super) fn desk_aside_review_open(&self) -> bool {
        self.desk_is_open() && matches!(self.desk.page(), Some(Page::ConfirmAside { .. }))
    }

    fn refresh_desk_aside(&mut self) {
        if let Some(Page::ConfirmAside {
            plan,
            disarmed: None,
        }) = self.desk.page()
            && self.desk_aside_plan(&plan.authority.lead_id).as_ref() != Some(plan)
        {
            self.disarm_desk_aside(ReviewDisarmed::State);
        }
    }

    fn disarm_desk_aside(&mut self, reason: ReviewDisarmed) {
        if let Some((Page::ConfirmAside { disarmed, .. }, _)) = self.desk.pages.last_mut() {
            disarmed.get_or_insert(reason);
            self.invalidate_desk_paint();
        }
    }

    fn confirm_desk_aside(&mut self, plan: AsidePlan) {
        let lead = plan.authority.lead_id.clone();
        if !self.drain_feed() {
            return;
        }
        self.refresh_desk_aside();
        if !self.desk_is_open()
            || !matches!(self.desk.page(), Some(Page::ConfirmAside { plan: current, disarmed: None }) if *current == plan)
            || !self
                .desk
                .hits
                .iter()
                .any(|hit| matches!(&hit.action, Action::ConfirmAside(painted) if *painted == plan))
        {
            return;
        }
        self.desk.aside.insert(lead.clone());
        self.open_project_desk();
        self.desk.select(Some(RowId::Aside));
        self.notice(
            Severity::Info,
            format!("{} set aside · work continues", self.agent_name(&lead)),
        );
    }

    pub(super) fn dismiss_project_desk(&mut self) {
        self.close_desk();
        self.leave_project_command_target();
    }

    fn close_desk(&mut self) {
        self.leave_project_prompt_page();
        self.desk.pages.clear();
        self.desk.reset_render();
        if let Some(focus) = self.desk.return_focus.take() {
            self.focus = focus;
        }
        self.dirty = true;
    }

    fn desk_back(&mut self) {
        if matches!(
            self.desk.page(),
            Some(Page::NewTopic(_) | Page::RenameTopic(_, _))
        ) {
            self.clear_topic_subject();
        }
        self.leave_project_prompt_page();
        self.desk.pages.pop();
        self.desk.reset_render();
        if self.desk.pages.is_empty() {
            self.close_desk();
        }
        self.dirty = true;
    }

    pub(super) fn leave_project_command_target(&mut self) {
        self.desk.chosen_for_command = None;
    }

    fn desk_open_chat(&mut self, id: AgentId) {
        if self.desk_row_agent(&id).is_none() {
            return;
        }
        self.acknowledge_project_open(&id);
        self.close_desk();
        self.leave_project_command_target();
        self.clear_active_topic();
        self.selected = Some(id);
        self.focus = Focus::Transcript;
        self.project_layout_only();
        self.sync_editor_agent();
        self.dirty = true;
    }

    pub(super) fn look_at_project_lead(&mut self) {
        if let Some(lead) = self.desk_context_target() {
            self.desk_open_chat(lead);
        }
    }

    fn desk_requests(&self, root: &AgentId, lead: Option<&AgentId>) -> Vec<Row> {
        self.inbox
            .requests
            .iter()
            .filter_map(|req| {
                let branch = self.project_lead_for(root, &req.agent_id)?;
                if lead.is_some_and(|lead| lead != &branch) {
                    return None;
                }
                let requester = self.desk_agent_label(&req.agent_id, 20);
                let label = if lead.is_some() || req.agent_id == branch {
                    requester
                } else {
                    format!("{} / {requester}", self.desk_agent_label(&branch, 16))
                };
                Some(Row::new(
                    RowId::Decision(req.id.clone()),
                    label,
                    "Decision",
                    desk_request_cue(req),
                ))
            })
            .collect()
    }

    fn desk_branch_request(&self, root: &AgentId, lead: &AgentId) -> Option<&InteractionRequest> {
        self.inbox
            .requests
            .iter()
            .find(|r| self.project_lead_for(root, &r.agent_id).as_ref() == Some(lead))
    }

    fn desk_branch_needs_owner(&self, root: &AgentId, lead: &AgentId) -> bool {
        self.desk_branch_request(root, lead).is_some()
            || self.agents.iter().any(|r| {
                r.open_requests > 0 && self.project_lead_for(root, &r.id).as_ref() == Some(lead)
            })
    }

    fn desk_is_filtered(&self, root: &AgentId, lead: &AgentId) -> bool {
        self.desk.aside.contains(lead)
            && !self.desk_pinned(lead)
            && !self.desk_branch_needs_owner(root, lead)
    }

    fn desk_agent_label(&self, id: &AgentId, width: usize) -> String {
        self.agent_label(id, width)
    }

    fn desk_label(&self, id: &AgentId) -> Option<(String, String)> {
        let row = self.desk_row_agent(id)?;
        Some((
            self.desk_agent_label(id, 24),
            safe_inline(&super::chat_details::session_status(row)),
        ))
    }

    fn desk_project_rows(&self, page: &Page) -> Vec<Row> {
        let root = self.desk.root.as_ref();
        if matches!(page, Page::Projects) && root.is_none() {
            return self
                .chat_rows()
                .into_iter()
                .filter(|r| r.root.is_none())
                .filter_map(|r| {
                    let (name, state) = self.desk_label(&r.row.id)?;
                    Some(Row::new(
                        RowId::Chat(r.row.id.clone()),
                        name,
                        state,
                        "Unrooted chat",
                    ))
                })
                .collect();
        }
        let Some(root) = root else {
            return Vec::new();
        };
        let choose = *page == Page::ChooseCommand;
        let shelf = *page == Page::Aside;
        let mut rows = Vec::new();
        if !choose && !shelf {
            rows.push(Row::new(
                RowId::General(root.clone()),
                "General",
                self.agent_name(root),
                "Owner and director conversation",
            ));
        }
        let tree = self.chat_rows();
        let mut hidden = 0;
        for member in &tree {
            let row = member.row;
            if member.root.is_none() && !shelf && !choose {
                if let Some((name, state)) = self.desk_label(&row.id) {
                    rows.push(Row::new(
                        RowId::Chat(row.id.clone()),
                        name,
                        state,
                        "Unrooted chat",
                    ));
                }
                continue;
            }
            if member.root != Some(root) || row.id == *root {
                continue;
            }
            let Some(lead) = self.project_lead_for(root, &row.id) else {
                continue;
            };
            let filtered = self.desk_is_filtered(root, &lead);
            if row.id != lead {
                if !choose
                    && !shelf
                    && !filtered
                    && self.desk.expanded.contains(&lead)
                    && let Some((name, state)) = self.desk_label(&row.id)
                {
                    rows.push(Row::new(
                        RowId::Chat(row.id.clone()),
                        format!("{}└ {name}", "  ".repeat(member.level.min(5) - 1)),
                        state,
                        row.parent_id
                            .as_ref()
                            .map(|parent| format!("Reports to {}", self.agent_name(parent)))
                            .unwrap_or_default(),
                    ));
                }
                continue;
            }
            if filtered {
                hidden += 1;
            }
            if (shelf && !self.desk.aside.contains(&lead)) || (!choose && !shelf && filtered) {
                continue;
            }
            let Some((name, state)) = self.desk_label(&row.id) else {
                continue;
            };
            let disclosure = if !choose
                && !shelf
                && tree
                    .iter()
                    .any(|worker| worker.row.parent_id.as_ref() == Some(&lead))
            {
                if self.desk.expanded.contains(&lead) {
                    "▾ "
                } else {
                    "▸ "
                }
            } else {
                ""
            };
            let needs = self.desk_branch_needs_owner(root, &lead);
            let update = self.desk_latest_update(&lead);
            let gap = self.project_history_incomplete(&lead);
            let right = match (needs, update.is_some(), gap) {
                (true, true, _) => "Inbox · Update",
                (true, false, _) => "Inbox",
                (false, true, _) => "Update",
                (false, false, true) => "History gap",
                _ => &state,
            };
            // Don't hide the gap when this row also carries decision or
            // progress cues. Keep the handler at the front of the detail.
            let right = if gap && (needs || update.is_some()) {
                format!("{right} !")
            } else {
                right.to_owned()
            };
            let mut detail = self.desk_handler(&lead);
            if let Some(stage) = self.lightweight_stage_label(&lead) {
                detail = format!("{stage} · {detail}");
            }
            if self.desk_chat_draft_present(&lead) {
                detail.push_str(" · Lead draft held");
            }
            if self.desk_topic_drafts_present(&lead) {
                detail.push_str(" · Topic draft held");
            }
            if gap {
                detail.push_str(" · History incomplete");
            }
            let cue = self
                .desk_branch_request(root, &lead)
                .map(desk_request_cue)
                .or_else(|| needs.then(|| "Open request · check Inbox".into()))
                .or(update)
                .or_else(|| {
                    row.last_activity
                        .as_ref()
                        .map(|last| preview_line(&last.summary))
                })
                .filter(|cue| !cue.is_empty() && cue != &right);
            // The badge and the lifecycle describe different things. Retain
            // a non-running state ahead of the excerpt, not in place of the
            // handler or draft cues on narrow screens.
            let cue = if right != state && row.lifecycle != Lifecycle::Running {
                Some(cue.map_or_else(|| state.clone(), |cue| format!("{state} · {cue}")))
            } else {
                cue
            };
            rows.push(
                Row::new(
                    RowId::Lead(lead),
                    format!("{disclosure}{name}"),
                    right,
                    cue.clone().unwrap_or_else(|| detail.clone()),
                )
                .with_detail(if cue.is_some() { detail } else { String::new() }),
            );
        }
        let aside = self
            .desk
            .aside
            .iter()
            .filter(|id| self.desk_verified_lead(root, id))
            .count();
        if !shelf && !choose && aside > 0 {
            rows.push(Row::new(
                RowId::Aside,
                "Set aside",
                aside.to_string(),
                format!("{hidden} hidden · still working independently"),
            ));
        }
        if !choose && !shelf && self.director_topics_available() {
            rows.extend(self.director_topic_rows(None));
        }
        rows
    }

    fn desk_rows(&self) -> Vec<Row> {
        match self.desk.page() {
            Some(page @ (Page::Projects | Page::Aside | Page::ChooseCommand)) => {
                self.desk_project_rows(page)
            }
            Some(Page::Overview(lead)) => {
                let is_lightweight = self
                    .desk_row_agent(lead)
                    .is_some_and(|row| row.lightweight_name_revision.is_some());
                let mut rows = if is_lightweight {
                    Vec::new()
                } else {
                    self.desk_topic_rows(lead)
                };
                if !is_lightweight && let Some(root) = &self.desk.root {
                    rows.extend(self.desk_requests(root, Some(lead)));
                }
                if let Some((name, state)) = self.desk_label(lead)
                    && let Some(row) = self.desk_row_agent(lead)
                {
                    let location = super::workspace_header_label(row)
                        .unwrap_or_else(|| compact_tail(&row.cwd.to_string_lossy(), 25));
                    let mut context = self
                        .lightweight_stage_label(lead)
                        .map_or_else(|| safe_inline(&location), str::to_owned);
                    if let Some(diff) = row.diffstat {
                        context.push_str(&format!(" · +{} -{}", diff.added, diff.removed));
                    }
                    if self.desk_chat_draft_present(lead) {
                        context.push_str(" · Draft held");
                    }
                    rows.push(Row::new(
                        RowId::Chat(lead.clone()),
                        format!("{name} · lead chat"),
                        state,
                        context,
                    ));
                }
                if is_lightweight {
                    rows.extend(
                        self.local_held_checks(lead)
                            .map(|(params, status, number)| {
                                Row::new(
                                    RowId::HeldRecovery(params.clone(), false),
                                    "Check held recovery",
                                    number.map_or_else(
                                        || "Read only".into(),
                                        |n| format!("Check #{n}"),
                                    ),
                                    status,
                                )
                            }),
                    );
                    if let Some(params) = self.latest_recovered_input(lead) {
                        rows.push(Row::new(
                            RowId::HeldRecovery(params.clone(), true),
                            "Recovered input",
                            "Read only",
                            "Latest confirmed recovery",
                        ));
                    }
                    if let Some(root) = &self.desk.root {
                        rows.extend(self.lightweight_workers(root, lead).map(|worker| {
                            let name = self.desk_agent_label(&worker.id, 26);
                            let location = super::workspace_header_label(worker)
                                .unwrap_or_else(|| "Managed workspace".into());
                            Row::new(
                                RowId::Chat(worker.id.clone()),
                                name,
                                "Implementer",
                                safe_inline(&location),
                            )
                        }));
                        rows.extend(self.desk_requests(root, Some(lead)));
                    }
                    if self
                        .desk
                        .root
                        .as_ref()
                        .is_some_and(|root| self.project_first_prompt(root, lead).is_some())
                    {
                        rows.push(Row::new(
                            RowId::FirstPrompt(lead.clone()),
                            "First prompt",
                            "Local copy",
                            "Read only · this TUI",
                        ));
                    }
                    rows.extend(self.desk_topic_rows(lead));
                }
                rows
            }
            Some(Page::Updates) => self.desk_updates_rows(),
            _ => Vec::new(),
        }
    }

    fn activate_desk_row(&mut self, id: RowId) {
        let Some(page) = self.desk.page().cloned() else {
            return;
        };
        if !self.desk_rows().iter().any(|row| row.id == id) {
            return;
        }
        match id {
            RowId::General(id) | RowId::Chat(id) => self.desk_open_chat(id),
            RowId::FirstPrompt(lead) => self.open_project_first_prompt(&lead),
            RowId::HeldRecovery(params, historical) => {
                if page == Page::Overview(params.id.clone())
                    && self.start_held_status_check(params.clone(), historical)
                    && historical
                {
                    self.desk.recovery_reader = Some(params);
                }
            }
            RowId::Lead(lead) if page == Page::ChooseCommand => {
                let Some(root) = self.desk.root.clone() else {
                    return;
                };
                self.close_desk();
                self.desk.chosen_for_command = Some((root, lead));
                self.finish_project_command_target();
            }
            RowId::Lead(lead) if page == Page::Aside => {
                self.desk.aside.remove(&lead);
                self.desk.select(None);
                self.notice(
                    Severity::Info,
                    format!("{} restored to the Desk", self.agent_name(&lead)),
                );
            }
            RowId::Lead(lead) => self.open_project_overview(lead),
            RowId::Progress(lead, id) => self.desk_open_progress_source(lead, id),
            RowId::Topic(id) => self.desk_activate_topic(&id),
            RowId::Aside => self.open_project_set_aside(),
            RowId::Decision(id) => {
                self.open_desk_decision(&id);
            }
        }
    }

    pub(super) fn held_status_overview(&self, lead: &AgentId) -> bool {
        self.input_owner() == InputOwner::Desk
            && matches!(self.desk.page(), Some(Page::Overview(current)) if current == lead)
            && self
                .desk
                .root
                .as_ref()
                .is_some_and(|root| self.desk_verified_lead(root, lead))
    }

    pub(super) fn latest_recovered_input(
        &self,
        lead: &AgentId,
    ) -> Option<&demi_protocol::project::ProjectRecoverHeldParams> {
        let params = self.desk_row_agent(lead)?.last_held_recovery.as_ref()?;
        (&params.id == lead
            && &params.authority.lead_id == lead
            && !self.has_local_held_check(params))
        .then_some(params)
    }

    pub(super) fn show_recovered_input(
        &mut self,
        params: &demi_protocol::project::ProjectRecoverHeldParams,
        result: Result<Option<demi_protocol::daemon::InterruptResult>, String>,
    ) {
        if self.desk.recovery_reader.as_ref() != Some(params) {
            return;
        }
        self.desk.recovery_reader = None;
        if !self.held_status_overview(&params.id)
            || self.latest_recovered_input(&params.id) != Some(params)
        {
            return;
        }
        match result {
            Ok(Some(receipt)) => {
                self.message.open_notice_snapshot(super::message::message_text(&format!(
                    "Recovered input for {}\n\nHistorical read-only copy. Nothing was added to the draft or sent. Check the chat and current draft before reusing this text.\n\n{}",
                    self.agent_name(&params.id), receipt.cleared.join("\n\n")
                )));
                self.dirty = true;
            }
            Ok(None) => self.notice(
                Severity::Warning,
                "This recovery receipt is no longer available · nothing changed",
            ),
            Err(error) => self.notice(
                Severity::Warning,
                format!("Could not read recovered input: {error}"),
            ),
        }
    }

    fn activate_desk_action(&mut self, action: Action) {
        match action {
            Action::Row(id) => self.activate_desk_row(id),
            Action::Back => self.desk_back(),
            Action::Lead(lead) if self.desk_context_target().as_ref() == Some(&lead) => {
                self.look_at_project_lead()
            }
            Action::Handoff(lead, intent)
                if self.desk_handoff_action(&lead) == Some(intent.clone()) =>
            {
                self.open_desk_handoff(&lead)
            }
            Action::NewTopic(lead) if self.desk_context_target().as_ref() == Some(&lead) => {
                self.new_project_topic()
            }
            Action::Updates => self.open_project_updates(),
            Action::Acknowledge(kind, params) => {
                self.acknowledge_desk_updates(kind, params);
            }
            Action::ConfirmAside(plan) => self.confirm_desk_aside(plan),
            Action::NewProject(root)
                if self.desk.root.as_ref() == Some(&root)
                    && self.desk.page() == Some(&Page::Projects) =>
            {
                self.open_project_prompt()
            }
            Action::ProjectPrompt(intent) => self.activate_project_prompt_action(intent),
            Action::DoneProjectPrompt(intent) => self.finish_created_prompt(intent),
            Action::RenameProject(root, lead, revision)
                if self.desk.root.as_ref() == Some(&root)
                    && self.project_rename_target() == Some((lead.clone(), revision)) =>
            {
                self.open_project_rename()
            }
            _ => {}
        }
        self.dirty = true;
    }

    pub(super) fn desk_aside_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if ASIDE_ACCEPT.disarms(key) {
            self.disarm_desk_aside(ReviewDisarmed::Input);
            return;
        }
        if !key.modifiers.is_empty() {
            return;
        }
        self.desk.press = None;
        if key.code == KeyCode::Esc {
            self.desk_back();
        } else if key.code == ASIDE_ACCEPT.key()
            && let Some(Page::ConfirmAside {
                plan,
                disarmed: None,
            }) = self.desk.page()
        {
            self.confirm_desk_aside(plan.clone());
        }
    }

    pub(super) fn handle_project_key(&mut self, key: KeyEvent) -> bool {
        if !self.desk_is_open() {
            return false;
        }
        if self.project_prompt_key(key) {
            return true;
        }
        if self.desk_topic_entry_active() {
            self.desk_subject_key(key);
            return true;
        }
        if !key.modifiers.is_empty() {
            return true;
        }
        if key.kind == KeyEventKind::Release {
            return true;
        }
        let rows = self.desk_rows();
        let index = self
            .desk
            .selected()
            .and_then(|id| rows.iter().position(|row| &row.id == id));
        let jump = match key.code {
            KeyCode::Char('j') | KeyCode::Down => Some(1),
            KeyCode::Char('k') | KeyCode::Up => Some(-1),
            KeyCode::PageDown => Some(isize::from(self.desk.pane.height as i16 / 2).max(1)),
            KeyCode::PageUp => Some(-isize::from(self.desk.pane.height as i16 / 2).max(1)),
            _ => None,
        };
        if let Some(step) = jump {
            if matches!(self.desk.page(), Some(Page::Progress(_, _))) {
                self.desk.scroll = self.desk.scroll.saturating_add_signed(step);
                self.desk.update.cancel_advance();
                self.invalidate_desk_paint();
                return true;
            }
            let next = index
                .map_or(0, |index| index.saturating_add_signed(step))
                .min(rows.len().saturating_sub(1));
            self.desk.select(rows.get(next).map(|row| row.id.clone()));
        } else if key.kind == KeyEventKind::Press {
            match key.code {
                KeyCode::Esc => self.desk_back(),
                KeyCode::Char('?') => self.help = true,
                KeyCode::Left | KeyCode::Right if self.desk.page() == Some(&Page::Projects) => {
                    if let Some(lead) = self.desk_context_target() {
                        if key.code == KeyCode::Right {
                            self.desk.expanded.insert(lead);
                        } else {
                            self.desk.expanded.remove(&lead);
                            self.desk.select(Some(RowId::Lead(lead)));
                        }
                    }
                }
                KeyCode::Enter => {
                    if self.desk.selection_visible
                        && let Some(id) = self.desk.selected().cloned()
                    {
                        self.activate_desk_row(id);
                    }
                }
                KeyCode::Char('l')
                    if matches!(
                        self.desk.page(),
                        Some(Page::Overview(_) | Page::Progress(_, _))
                    ) =>
                {
                    self.look_at_project_lead()
                }
                KeyCode::Char('n') if self.desk.page() == Some(&Page::Projects) => {
                    self.open_project_prompt();
                    if self.project_prompt_page() {
                        self.review_suffix_down = Some(key.code);
                    }
                }
                KeyCode::Char('n') if matches!(self.desk.page(), Some(Page::Overview(_))) => {
                    self.new_project_topic()
                }
                KeyCode::Char('r') if self.can_rename_selected_topic() => self.open_topic_rename(),
                KeyCode::Char('r') if self.project_rename_target().is_some() => {
                    self.open_project_rename()
                }
                KeyCode::Char('d' | 'h') if matches!(self.desk.page(), Some(Page::Overview(_))) => {
                    if let Some(lead) = self.desk_context_target() {
                        self.open_desk_handoff(&lead);
                    }
                }
                KeyCode::Char('a') => {
                    self.acknowledge_painted_desk_update(AckKind::Selected, Instant::now())
                }
                KeyCode::Char('b') => {
                    self.acknowledge_painted_desk_update(AckKind::Visible, Instant::now())
                }
                KeyCode::Char('s')
                    if self.desk.page() == Some(&Page::Updates) && self.desk.selection_visible =>
                {
                    if let Some(RowId::Progress(lead, id)) = self.desk.selected().cloned() {
                        self.desk_open_progress_source(lead, id);
                    }
                }
                _ => {}
            }
        }
        self.dirty = true;
        true
    }

    pub(super) fn desk_mouse(&mut self, kind: MouseEventKind, at: Position) {
        if let Some(delta) = super::mouse::wheel_delta(kind) {
            // A release after a wheel is not a click, even at a list boundary
            // or if the pointer left the pane before the wheel report.
            self.desk.press = None;
            if !self.desk.pane.contains(at) {
                return;
            }
            if matches!(self.desk.page(), Some(Page::Progress(_, _))) {
                self.desk.scroll = self.desk.scroll.saturating_add_signed(delta);
                self.desk.update.cancel_advance();
                self.invalidate_desk_paint();
            } else {
                let rows = self.desk_rows();
                let next = self
                    .desk
                    .selected()
                    .and_then(|id| rows.iter().position(|row| &row.id == id))
                    .map_or(0, |i| i.saturating_add_signed(delta.signum()))
                    .min(rows.len().saturating_sub(1));
                let next = rows.get(next).map(|row| row.id.clone());
                // Match keyboard movement on Updates, even at a list edge:
                // cancel deferred advancement and require fresh painted hits.
                if self.desk_on_updates() || self.desk.selected() != next.as_ref() {
                    self.desk.select(next);
                    self.dirty = true;
                }
            }
            return;
        }
        let hit = self
            .desk
            .hits
            .iter()
            .find(|hit| hit.area.contains(at))
            .cloned();
        match kind {
            MouseEventKind::Down(MouseButton::Left) => self.desk.press = hit,
            MouseEventKind::Drag(MouseButton::Left) => self.desk.press = None,
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(hit) = self
                    .desk
                    .press
                    .take()
                    .filter(|press| Some(press) == hit.as_ref())
                {
                    match &hit.action {
                        Action::Row(id) if self.desk.selected() != Some(id) => {
                            if self.desk_rows().iter().any(|r| &r.id == id) {
                                self.desk.select(Some(id.clone()));
                                self.dirty = true;
                            }
                        }
                        _ => self.activate_desk_action(hit.action),
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn draw_project_desk(&mut self, frame: &mut Frame<'_>, mut area: Rect) {
        frame.render_widget(Clear, area);
        self.hit_rects.transcript_hidden = true;
        self.desk.pane = area;
        self.refresh_desk_aside();
        self.desk.hits.clear();
        self.desk.selection_visible = false;
        let Some(page) = self.desk.page().cloned() else {
            return;
        };
        if area.is_empty() {
            self.desk.press = None;
            return;
        }
        let title = match &page {
            Page::Projects => "Project desk".to_owned(),
            Page::Overview(lead) => format!("{} / Overview", self.agent_name(lead)),
            Page::Aside => "Desk / Set aside".to_owned(),
            Page::Updates => "Updates".to_owned(),
            Page::Progress(lead, _) => format!("Updates / {}", self.agent_name(lead)),
            Page::ChooseCommand => "Choose project for commands".to_owned(),
            Page::ConfirmAside { plan, .. } => format!("Set {} aside?", plan.label),
            Page::NewTopic(lead) => format!("{} / New discussion", self.agent_name(lead)),
            Page::RenameTopic(_, _) => "Rename discussion".into(),
            Page::NewProject => "New project".into(),
            Page::RenameProject(..) => "Rename project".into(),
        };
        let top = take_rows(&mut area, 1);
        self.desk_line(frame, top, &title, "Esc back", false, Some(Action::Back));
        if area.height >= 10 {
            let rule = take_rows(&mut area, 1);
            frame.render_widget(
                Paragraph::new("─".repeat(rule.width as usize)).style(theme::MUTED),
                rule,
            );
        }
        let foot_height = u16::from(area.height >= 4);
        let draft = self.painted_chat_draft();
        let draft_height =
            u16::from(area.height >= 7 && draft.is_some() && !self.project_prompt_page());
        let rename_height = u16::from(
            area.height >= 8
                && area.width >= 24
                && matches!(page, Page::Projects | Page::Overview(_))
                && self
                    .desk
                    .root
                    .as_ref()
                    .is_some_and(|root| self.lightweight_rename_context(root)),
        );
        let content_height = area.height - foot_height - draft_height - rename_height;
        let content = take_rows(&mut area, content_height);
        let mut aside_painted = None;
        let excerpt_painted = match &page {
            Page::NewTopic(_) | Page::RenameTopic(_, _) => {
                self.draw_desk_subject(frame, content, matches!(page, Page::RenameTopic(_, _)));
                false
            }
            Page::NewProject | Page::RenameProject(..) => {
                self.draw_project_prompt(frame, content, &page);
                false
            }
            Page::ConfirmAside { plan, disarmed } => {
                if let Some(reason) = disarmed {
                    frame.render_widget(
                        Paragraph::new(reason.label("Review"))
                            .wrap(ratatui::widgets::Wrap { trim: false }),
                        content,
                    );
                } else {
                    aside_painted = self.draw_desk_aside(frame, content, plan);
                }
                false
            }
            Page::Progress(lead, id) => self.draw_desk_progress(frame, content, lead, id),
            _ => {
                self.draw_desk_rows(frame, content, &page);
                false
            }
        };
        if let Some(draft) = draft.filter(|_| draft_height > 0) {
            self.desk_line(frame, take_rows(&mut area, 1), &draft, "", false, None);
        }
        if rename_height > 0 {
            let rename = take_rows(&mut area, 1);
            if let Some((lead, revision)) = self.project_rename_target()
                && !self.can_rename_selected_topic()
                && let Some(root) = self.desk.root.clone()
            {
                self.desk_line(
                    frame,
                    rename,
                    "r rename project",
                    "",
                    false,
                    Some(Action::RenameProject(root, lead, revision)),
                );
            }
        }
        if !area.is_empty() {
            match &page {
                Page::Overview(lead) => {
                    let third = area.width / 3;
                    let intent = self.desk_handoff_action(lead);
                    let label = intent.as_ref().map_or("", HandoffAction::label);
                    self.desk_line(
                        frame,
                        Rect::new(area.x, area.y, third, 1),
                        "l lead",
                        "",
                        false,
                        Some(Action::Lead(lead.clone())),
                    );
                    if self.project_accepts_director_discussion(lead) {
                        self.desk_line(
                            frame,
                            Rect::new(area.x + third, area.y, third, 1),
                            if self.local_topic_has_text(Some(lead)) {
                                "n resume"
                            } else {
                                "n topic"
                            },
                            "",
                            false,
                            Some(Action::NewTopic(lead.clone())),
                        );
                    }
                    self.desk_line(
                        frame,
                        Rect::new(area.x + 2 * third, area.y, area.width - 2 * third, 1),
                        label,
                        "",
                        false,
                        intent.map(|intent| Action::Handoff(lead.clone(), intent)),
                    );
                }
                Page::Projects => {
                    if let Some(root) = self
                        .desk
                        .root
                        .clone()
                        .filter(|_| self.lightweight_project_available())
                        && area.width >= 22
                    {
                        let action = self.project_prompt_entry_label(&root);
                        let split = area.width - 8;
                        let action_width = if area.width >= 42 { split - 12 } else { split };
                        self.desk_line(
                            frame,
                            Rect::new(area.x, area.y, action_width, 1),
                            action,
                            "",
                            false,
                            Some(Action::NewProject(root)),
                        );
                        if action_width < split {
                            self.desk_line(
                                frame,
                                Rect::new(area.x + action_width + 1, area.y, 10, 1),
                                "Enter open",
                                "",
                                false,
                                None,
                            );
                        }
                        self.desk_line(
                            frame,
                            Rect::new(area.x + split + 1, area.y, 7, 1),
                            "Updates",
                            "",
                            false,
                            Some(Action::Updates),
                        );
                    } else {
                        self.desk_line(
                            frame,
                            area,
                            "↑↓ move · Enter open · ←→ tree",
                            "Updates",
                            false,
                            Some(Action::Updates),
                        );
                    }
                }
                Page::Updates | Page::Progress(_, _) => {
                    self.draw_desk_update_footer(frame, area, &page, excerpt_painted);
                }
                Page::Aside => self.desk_line(frame, area, "Enter bring back", "", false, None),
                Page::ChooseCommand => {
                    self.desk_line(frame, area, "Enter actions", "", false, None)
                }
                Page::ConfirmAside { .. } => {
                    let button = ASIDE_ACCEPT.label();
                    if let Some(plan) = aside_painted
                        && usize::from(area.width) >= button.len()
                    {
                        self.desk_line(
                            frame,
                            Rect::new(area.x, area.y, button.len() as u16, 1),
                            &button,
                            "",
                            false,
                            Some(Action::ConfirmAside(plan)),
                        );
                    }
                }
                Page::NewTopic(_)
                | Page::RenameTopic(_, _)
                | Page::NewProject
                | Page::RenameProject(..) => {}
            }
        }
        if self
            .desk
            .press
            .as_ref()
            .is_some_and(|press| !self.desk.hits.contains(press))
        {
            self.desk.press = None;
        }
    }

    fn draw_desk_aside(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        plan: &AsidePlan,
    ) -> Option<AsidePlan> {
        if area.is_empty() {
            return None;
        }
        let review = [
            format!("Hide {} from the active list.", plan.label),
            "Work continues. The handler does not change.".into(),
            "Requests stay in Inbox. Progress stays in Updates. Drafts stay with the project."
                .into(),
        ];
        let lines: Vec<_> = review
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line(Line::raw(line), area.width.into()))
            .collect();
        let fits = lines.len() <= usize::from(area.height);
        frame.render_widget(
            if fits {
                Paragraph::new(lines)
            } else {
                Paragraph::new("Resize or Esc to cancel")
            },
            area,
        );
        fits.then(|| plan.clone())
    }

    fn draw_desk_rows(&mut self, frame: &mut Frame<'_>, mut area: Rect, page: &Page) {
        // Show the two attention lanes before rows. Both counts reflect the
        // current view and don't claim that an independently read result was seen.
        if *page == Page::Updates && area.height > 3 {
            let needs = self
                .desk
                .root
                .as_ref()
                .map_or(0, |root| self.desk_requests(root, None).len());
            let progress = self.desk_update_count();
            self.desk_line(
                frame,
                take_rows(&mut area, 1),
                &format!("Needs you · {needs}"),
                &progress.map_or_else(
                    || "Progress · checking".into(),
                    |count| format!("Progress · {count}"),
                ),
                false,
                None,
            );
        }
        if let Page::Overview(lead) = page
            && area.height > 4
        {
            if self.project_accepts_director_discussion(lead)
                && let Some(root) = &self.desk.root
            {
                let recipient = self.desk_agent_label(root, 21);
                self.desk_line(
                    frame,
                    take_rows(&mut area, 1),
                    &format!("Discuss with {recipient}"),
                    "",
                    false,
                    None,
                );
            }
            self.desk_line(
                frame,
                take_rows(&mut area, 1),
                self.topic_overview_line(lead),
                "",
                false,
                None,
            );
            if area.height >= 8 {
                let handler = self.desk_handler(lead);
                self.desk_line(frame, take_rows(&mut area, 1), &handler, "", false, None);
            }
            if area.height >= 10 {
                take_rows(&mut area, 1);
            }
        }
        let rows = self.desk_rows();
        let index = match self.desk.selected() {
            Some(id) => rows.iter().position(|row| &row.id == id),
            None => {
                if let Some((_, selection)) = self.desk.pages.last_mut() {
                    *selection = rows.first().map(|row| row.id.clone());
                }
                (!rows.is_empty()).then_some(0)
            }
        };
        let selected_summary = area.height >= 9
            && matches!(page, Page::Projects | Page::Overview(_))
            && index.is_some_and(|i| !matches!(rows[i].id, RowId::General(_) | RowId::Aside));
        let summary_area = if selected_summary {
            area.height -= 2;
            Rect::new(area.x, area.bottom() + 1, area.width, 1)
        } else {
            Rect::default()
        };
        let row_height = if area.width < 80
            && rows.iter().any(|row| !row.detail.is_empty())
            && rows.len().saturating_mul(3) <= area.height as usize
        {
            3
        } else if area.height >= 5 {
            2
        } else {
            1
        };
        let capacity = usize::from(area.height / row_height);
        if capacity == 0 {
            return;
        }
        if let Some(index) = index {
            scroll_into_view(&mut self.desk.scroll, index, capacity);
        }
        self.desk.scroll = self.desk.scroll.min(rows.len().saturating_sub(capacity));
        for (i, row) in rows
            .iter()
            .enumerate()
            .skip(self.desk.scroll)
            .take(capacity)
        {
            let at = take_rows(&mut area, row_height);
            let selected = index == Some(i);
            self.desk.selection_visible |= selected;
            let title = format!("{} {}", if selected { "›" } else { " " }, row.title);
            self.desk_line(
                frame,
                Rect::new(at.x, at.y, at.width, 1),
                &title,
                &row.right,
                selected,
                None,
            );
            if row_height > 1 && !row.subtitle.is_empty() {
                let line = Line::styled(
                    format!("   {}", row.subtitle),
                    if row.right.contains("Inbox") || matches!(row.id, RowId::Decision(_)) {
                        theme::ATTENTION
                    } else {
                        theme::MUTED
                    },
                );
                let line = if row_height == 2 && at.width >= 80 && !row.detail.is_empty() {
                    let cue = demi_render::wrap::truncate(line, at.width as usize * 3 / 5);
                    Line::from(
                        [
                            cue.spans,
                            vec![Span::styled(format!("  ·  {}", row.detail), theme::MUTED)],
                        ]
                        .concat(),
                    )
                } else {
                    line
                };
                draw_desk_note(frame, Rect::new(at.x, at.y + 1, at.width, 1), line);
            }
            if row_height > 2 && !row.detail.is_empty() {
                draw_desk_note(
                    frame,
                    Rect::new(at.x, at.y + 2, at.width, 1),
                    Line::styled(format!("   {}", row.detail), theme::MUTED),
                );
            }
            self.desk.hits.push(Hit {
                area: at,
                action: Action::Row(row.id.clone()),
            });
        }
        if self.desk.selection_visible
            && !summary_area.is_empty()
            && let Some(i) = index
        {
            let row = &rows[i];
            let action = match row.id {
                RowId::Lead(_) => "Enter overview",
                RowId::Topic(_) if self.can_rename_selected_topic() => "Enter open · r rename",
                RowId::Topic(_) if row.right == "Read only" => "Enter read history",
                RowId::Topic(_) => "Enter topic with director",
                RowId::Decision(_) => "Enter review request",
                RowId::FirstPrompt(_) => "Enter read first prompt",
                RowId::HeldRecovery(_, true) => "Enter read recovered input",
                RowId::HeldRecovery(_, false) => "Enter check exact receipt",
                RowId::Chat(_) if row.right == "Implementer" => "Enter worker · then Space p w/e",
                RowId::Chat(_) => "Enter view chat",
                _ => "Enter open",
            };
            let context = if row_height == 2 && summary_area.width < 80 {
                row.detail.as_str()
            } else {
                ""
            };
            self.desk_line(frame, summary_area, action, context, false, None);
        }
        if rows.is_empty() && !area.is_empty() {
            let empty = match page {
                Page::Updates => self.desk_updates_empty(),
                Page::Aside => "No projects set aside.",
                Page::ChooseCommand => "No verified projects for this director.",
                Page::Overview(_) => "No discussions yet. Press n to start one.",
                _ => "No chats here yet.",
            };
            frame.render_widget(Paragraph::new(empty).style(theme::MUTED), area);
        }
    }

    /// Two columns with deterministic clipping. Keep an important right
    /// badge from displacing the stable identity on a phone.
    fn desk_line(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        left: &str,
        right: &str,
        selected: bool,
        action: Option<Action>,
    ) {
        if area.is_empty() {
            return;
        }
        let width = usize::from(area.width);
        let right = if right.width() <= width / 2 {
            right
        } else {
            ""
        };
        let left_width = width.saturating_sub(right.width() + usize::from(!right.is_empty()));
        let left = super::desk::clip(left, left_width);
        let gap = width.saturating_sub(left.width() + right.width());
        let badge = match right.strip_suffix(" !").unwrap_or(right) {
            "Inbox · Update" | "Inbox" | "Decision" => theme::ATTENTION,
            "Update" => theme::ACCENT,
            _ => theme::MUTED,
        };
        let line = Line::from(vec![
            Span::raw(left),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, badge),
        ]);
        frame.render_widget(
            Paragraph::new(if selected {
                line.style(theme::HIGHLIGHT_BOLD)
            } else {
                line
            }),
            area,
        );
        if let Some(action) = action {
            // A split label is two actions only when explicitly modeled by
            // the caller. Limit the active region to the actual label.
            let hit = if right.is_empty() {
                area
            } else {
                Rect::new(
                    area.right().saturating_sub(right.width() as u16),
                    area.y,
                    right.width() as u16,
                    1,
                )
            };
            self.desk.hits.push(Hit { area: hit, action });
        }
    }

    fn lightweight_rename_context(&self, root: &AgentId) -> bool {
        // Reserve space before recomputing the current frame’s painted row.
        match self.desk.page() {
            Some(Page::Overview(lead)) => self.desk_row_agent(lead).is_some_and(|r| r.lightweight_name_revision.is_some()),
            Some(Page::Projects) => self.desk.selected().is_some_and(|id| matches!(id, RowId::Lead(lead) if self.desk_verified_lead(root, lead) && self.desk_row_agent(lead).is_some_and(|r| r.lightweight_name_revision.is_some()))),
            _ => false,
        }
    }

    pub(super) fn lightweight_workers<'a>(
        &'a self,
        root: &AgentId,
        lead: &AgentId,
    ) -> impl Iterator<Item = &'a AgentRow> {
        let verified = self.desk_verified_lead(root, lead);
        let lead = lead.clone();
        let root = root.clone();
        self.agents.iter().filter(move |worker| {
            verified
                && worker.parent_id.as_ref() == Some(&lead)
                && self.project_lead_for(&root, &worker.id).as_ref() == Some(&lead)
                && worker.workspace_id.is_some()
                && worker.workspace_creator.as_ref() == Some(&worker.id)
                && worker.workspace_project_lead.as_ref() == Some(&worker.id)
        })
    }

    pub(super) fn lightweight_stage_label(&self, id: &AgentId) -> Option<&'static str> {
        self.desk_row_agent(id)?.lightweight_name_revision?;
        let root = self.director_root_for(id)?;
        Some(if self.lightweight_workers(&root, id).next().is_some() {
            "Implementation · see Desk"
        } else {
            "Discussion · no workspace"
        })
    }

    pub(super) fn desk_implementation_target(&self) -> Option<AgentId> {
        if self.desk_is_open()
            || self.active_topic().is_some()
            || self.has_explicit_project_scope()
            || !self.has_addressed_chat()
        {
            return None;
        }
        let selected = self.selected.as_ref()?;
        let root = self.desk_root()?;
        let lead = self.desk_row_agent(selected)?.parent_id.as_ref()?;
        self.desk_row_agent(lead)?.lightweight_name_revision?;
        self.lightweight_workers(&root, lead)
            .find(|worker| &worker.id == selected)
            .map(|worker| worker.id.clone())
    }

    fn desk_handler(&self, id: &AgentId) -> String {
        match self.direct_ready_authority(id) {
            Some(a) if a.handler == ProjectHandler::Director => {
                format!("{} handling", self.desk_agent_label(&a.director_id, 21))
            }
            Some(_) => "You handling".into(),
            None => self
                .direct_handler_label(id)
                .unwrap_or("Handler unverified")
                .into(),
        }
    }

    fn desk_chat_draft_present(&self, id: &AgentId) -> bool {
        let bound = self.current_prompt_scope() == Some(DraftScope::Chat(id.clone()));
        (if bound {
            !self.editor.text().is_empty()
        } else {
            self.drafts
                .get(id)
                .is_some_and(|draft| !draft.editor.text().is_empty())
        }) || self.prompt_stashes.contains_key(id)
    }

    /// A cue, not draft text. Never infer its address from the highlighted row.
    pub(super) fn painted_chat_draft(&self) -> Option<String> {
        let status = match (!self.editor.text().is_empty(), self.has_current_stash()) {
            (true, _) => "Draft held",
            (false, true) => "Stashed draft",
            _ => return None,
        };
        let scope = match self.current_prompt_scope()? {
            DraftScope::Chat(id) if self.director_root_for(&id).as_ref() == Some(&id) => {
                "General".into()
            }
            DraftScope::Chat(id) => self.desk_agent_label(&id, 24),
            DraftScope::NewProject(_) => return None,
            DraftScope::Topic(_, _) => {
                format!("Topic · {}", safe_inline(&self.active_topic()?.subject))
            }
        };
        Some(format!("{status} · {scope}"))
    }
    fn desk_authority_token(&self, lead: &AgentId) -> String {
        self.direct_ready_authority(lead).map_or_else(
            || "unverified".into(),
            |a| format!("{}:{:?}", a.revision, a.handler),
        )
    }
    fn desk_pinned(&self, lead: &AgentId) -> bool {
        self.direct_ready_authority(lead)
            .is_none_or(|a| a.handler != ProjectHandler::Director)
    }
    fn desk_handoff_action(&self, lead: &AgentId) -> Option<HandoffAction> {
        if self.desk_project_target().as_ref() != Some(lead) {
            return None;
        }
        let authority = self.direct_ready_authority(lead);
        Some(match authority {
            Some(a) if self.can_work_directly() => HandoffAction::Take(a),
            Some(a) if self.can_hand_back() => HandoffAction::Return(a),
            _ => HandoffAction::Inspect,
        })
    }
    fn open_desk_handoff(&mut self, lead: &AgentId) {
        if self.desk_project_target().as_ref() != Some(lead) {
            return;
        }
        if self.can_work_directly() {
            self.open_work_directly();
        } else if self.can_hand_back() {
            self.open_hand_back();
        } else {
            self.open_direct_details();
        }
    }
    fn open_desk_decision(&mut self, id: &RequestId) -> bool {
        self.open_request_by_id(id)
    }
}

fn draw_desk_note(frame: &mut Frame<'_>, area: Rect, line: Line<'static>) {
    frame.render_widget(
        Paragraph::new(demi_render::wrap::truncate(line, area.width as usize)),
        area,
    );
}

fn preview_line(text: &str) -> String {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let mut cue = safe_inline(lines.next().unwrap_or_default());
    if lines.next().is_some() && !cue.ends_with('…') {
        cue.push('…');
    }
    cue
}

fn desk_request_cue(request: &InteractionRequest) -> String {
    // Only the user-facing prompt belongs in a preview, not schema, hints,
    // native identifiers, tool arguments or the private routing metadata.
    let cue = preview_line(&request_message(request));
    if cue.is_empty() {
        "Review request in Inbox".into()
    } else {
        cue
    }
}

fn clip(text: &str, width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut room = width - 1;
    let mut out = String::new();
    for cluster in text.graphemes(true) {
        let w = cluster.width();
        if w > room {
            break;
        }
        room -= w;
        out.push_str(cluster);
    }
    out.push('…');
    out
}
