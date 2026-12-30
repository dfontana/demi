//! Director and project navigation. Highlighting a row never changes the chat recipient.
//!
//! Looking, selecting, filtering and acknowledging reports do not write
//! transcript folds or delivery receipts. Actual mutations cross their own
//! command paths and are never inferred from a highlight.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEventKind};
use demi_protocol::agent::{AgentRow, Lifecycle, Role};
use demi_protocol::ids::{AgentId, DeliveryId, RequestId};
use demi_protocol::interaction::InteractionRequest;
use demi_protocol::project::ObservedUpdate;
use demi_render::theme;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::board::safe_inline;
use super::feedback_layout::take_rows;
use super::host::{DeskWrite, DeskWriteResult};
use super::inbox::{compact_tail, request_message};
use super::message::RecoveryOrigin;
use super::message::Severity;
use super::surface;
use super::{App, Focus, InputOwner, OperationError, OperationResult, scroll_into_view};
use crate::worker::Work;

#[cfg(test)]
mod compact_tests;
mod overview;
#[cfg(test)]
mod overview_tests;
mod project_start;
#[cfg(test)]
mod project_tests;
#[cfg(test)]
mod tests;
mod updates;
mod work_status;

#[cfg(test)]
use demi_protocol::authority::ProjectAuthority;
use demi_protocol::authority::ProjectHandler;

pub(super) use super::drafts::DraftScope;
pub(super) use project_start::project_draft_slash;
pub(super) use updates::SendCatchUp;
use work_status::{BranchWork, DeskWork, WorkSelection};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Page {
    Directors {
        // Keep the order shown on entry. Arrivals must not move a choice
        // under the pointer, and a vanished director must not be replaced.
        roots: Arc<[AgentId]>,
        origin: Focus,
        scroll: usize,
        warning: Option<&'static str>,
    },
    Projects,
    Overview(AgentId),
    Updates,
    Report(AgentId, DeliveryId),
    ChooseCommand,
    NewProject,
    RenameProject(AgentId, u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CommandTarget {
    General(AgentId),
    Project { root: AgentId, lead: AgentId },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RowId {
    Director(AgentId),
    General(AgentId),
    Lead(AgentId),
    Chat(AgentId),
    FirstPrompt(AgentId),
    HeldRecovery(demi_protocol::project::ProjectRecoverHeldParams, bool),
    Decision(RequestId),
    Report(AgentId, DeliveryId),
}

struct Row {
    id: RowId,
    title: String,
    right: String,
    right_style: Style,
    subtitle: String,
    detail: String,
    compact: Option<CompactRow>,
}

#[derive(Default)]
struct CompactRow {
    /// For each visible edge from the lead: is there a later sibling?
    branch: Vec<bool>,
    disclosure: Disclosure,
    handler: Option<HandlerBadge>,
    draft: bool,
    held: bool,
    /// The selection has details not already apparent in its row.
    extra_detail: bool,
    /// Work state when an attention badge occupies the usual status column.
    state: String,
    /// Selected producer's process/turn context, separate from the cues below.
    work_detail: Option<WorkSelection>,
    wrap_cue: bool,
}

#[derive(Clone, Copy, Default)]
enum Disclosure {
    #[default]
    Hidden,
    Blank,
    Branch {
        expanded: bool,
    },
}

impl Disclosure {
    fn label(self) -> &'static str {
        match self {
            Self::Hidden => "",
            Self::Blank => "  ",
            Self::Branch { expanded: true } => "▾ ",
            Self::Branch { expanded: false } => "▸ ",
        }
    }
}

enum HandlerBadge {
    Owner,
    Director(AgentId),
    Unknown,
}

impl Row {
    fn new(
        id: RowId,
        title: impl Into<String>,
        right: impl Into<String>,
        subtitle: impl Into<String>,
    ) -> Self {
        let right_style = match id {
            RowId::Decision(_) => theme::ACCENT.bold(),
            RowId::Report(..) => theme::ACCENT,
            _ => theme::MUTED,
        };
        Self {
            id,
            title: title.into(),
            right: right.into(),
            right_style,
            subtitle: subtitle.into(),
            detail: String::new(),
            compact: None,
        }
    }

    fn with_badge_style(mut self, style: Style) -> Self {
        self.right_style = style;
        self
    }

    fn with_compact(mut self, compact: CompactRow, detail: String) -> Self {
        self.compact = Some(compact);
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
    Disclosure {
        lead: AgentId,
        expand: bool,
        capacity: usize,
    },
    Back,
    ReportLead {
        report: ObservedUpdate,
        acknowledge: bool,
    },
    Acknowledge(ObservedUpdate),
    NewDirector,
    NewProject(AgentId),
    ProjectPrompt(project_start::PromptAction),
    ProjectLaunch(AgentId, u64, super::PickerKind),
    ProjectMcp(AgentId, u64),
    ProjectRepository(AgentId, u64),
    DoneProjectPrompt(project_start::PromptAction),
    RenameProject(AgentId, AgentId, u64),
}

// The revision here is the same fence used by the existing rename form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OverviewRename {
    Project(AgentId, u64),
}

#[derive(Default)]
pub(super) struct Desk {
    root: Option<AgentId>,
    pages: Vec<(Page, Option<RowId>)>,
    return_focus: Option<Focus>,
    chosen_for_command: Option<CommandTarget>,
    expanded: HashSet<AgentId>,
    scroll: usize,
    selection_visible: bool,
    hits: Vec<Hit>,
    press: Option<Hit>,
    pane: Rect,
    update: updates::Updates,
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
        if let Some((page, row)) = self.pages.last_mut() {
            if let Page::Directors { warning, .. } = page {
                *warning = None;
            }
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
        self.desk_update_work()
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

    pub(super) fn project_overview(&self) -> bool {
        self.desk_is_open() && matches!(self.desk.page(), Some(Page::Overview(_)))
    }

    pub(super) fn choosing_command_target(&self) -> bool {
        self.desk_is_open() && matches!(self.desk.page(), Some(Page::ChooseCommand))
    }

    pub(super) fn overview_rename_target(&self) -> Option<OverviewRename> {
        if !self.project_overview() {
            return None;
        }
        self.project_rename_target()
            .map(|(lead, revision)| OverviewRename::Project(lead, revision))
    }

    pub(super) fn open_overview_rename(&mut self) {
        if self.overview_rename_target().is_some() {
            self.open_project_rename();
        }
    }

    fn desk_verified_lead(&self, root: &AgentId, lead: &AgentId) -> bool {
        self.project_lead_for(root, lead).as_ref() == Some(lead)
    }

    pub(super) fn desk_is_open(&self) -> bool {
        self.desk.page().is_some()
            && self.desk.root == self.desk_root()
            && !matches!(self.focus, Focus::Inbox | Focus::Board | Focus::Artifacts)
    }

    fn desk_context_target(&self) -> Option<AgentId> {
        let root = self.desk_root()?;
        let lead = if self.desk_is_open() {
            match self.desk.page()? {
                Page::Overview(lead) | Page::Report(lead, _) => lead.clone(),
                Page::ChooseCommand | Page::NewProject | Page::RenameProject(..) => return None,
                _ => match self.desk.selected()? {
                    RowId::Lead(lead) | RowId::Report(lead, _) => lead.clone(),
                    RowId::Chat(agent) => self.project_lead_for(&root, agent)?,
                    RowId::Decision(request) => {
                        let row = self.inbox.requests.iter().find(|r| &r.id == request)?;
                        self.project_lead_for(&root, &row.agent_id)?
                    }
                    _ => return None,
                },
            }
        } else if let Some(target) = &self.desk.chosen_for_command {
            match target {
                CommandTarget::General(_) => return None,
                CommandTarget::Project {
                    root: chosen_root,
                    lead,
                } if chosen_root == &root => lead.clone(),
                CommandTarget::Project { .. } => return None,
            }
        } else {
            self.project_lead_for(&root, self.selected.as_ref()?)?
        };
        self.desk_verified_lead(&root, &lead).then_some(lead)
    }

    pub(super) fn desk_project_target(&self) -> Option<AgentId> {
        self.desk_context_target()
    }

    /// Lifecycle commands in Desk address the highlighted General row, not
    /// the hidden chat recipient that supplied the Desk's director root.
    pub(super) fn desk_resume_target(&self) -> Option<&AgentRow> {
        if !self.desk_is_open() || self.desk.page() != Some(&Page::Projects) {
            return None;
        }
        let RowId::General(id) = self.desk.selected()? else {
            return None;
        };
        let row = self.desk_row_agent(id)?;
        (self.desk.root.as_ref() == Some(id)
            && row.role == Role::Director
            && row.parent_id.is_none())
        .then_some(row)
    }

    pub(super) fn desk_general_command_target(&self) -> Option<AgentId> {
        let Some(CommandTarget::General(root)) = &self.desk.chosen_for_command else {
            return None;
        };
        let row = self.desk_row_agent(root)?;
        (self.desk_root().as_ref() == Some(root)
            && row.role == Role::Director
            && self.director_root_for(root).as_ref() == Some(root))
        .then(|| root.clone())
    }

    pub(super) fn has_explicit_project_scope(&self) -> bool {
        matches!(
            self.desk.chosen_for_command.as_ref(),
            Some(CommandTarget::Project { .. })
        )
    }

    pub(super) fn has_explicit_command_target(&self) -> bool {
        self.desk.chosen_for_command.is_some()
    }

    pub(super) fn desk_location_label(&self) -> Option<String> {
        match self.desk.page().filter(|_| self.desk_is_open())? {
            Page::Directors { .. } if self.desk.root.is_none() && self.has_directors_control() => {
                None
            }
            Page::Directors { .. } => Some("Directors".into()),
            Page::Projects => Some("Project desk".into()),
            Page::Overview(lead) => Some(self.agent_name(lead)),
            // Updates and its report page already have their own headings.
            Page::Updates | Page::Report(..) => None,
            Page::ChooseCommand => Some("Choose target".into()),
            Page::NewProject => Some("New project".into()),
            Page::RenameProject(..) => Some("Rename project".into()),
        }
    }

    pub(super) fn desk_leader_scope(&self) -> Option<(String, String)> {
        if let Some(root) = self.desk_general_command_target() {
            let name = format!("General · {}", self.agent_name(&root));
            let token = format!("general:{root}:{name:?}");
            return Some((token, name));
        }
        let lead = self.desk_context_target()?;
        let root = self.desk_root()?;
        let authority = self.desk_authority_token(&lead);
        let name = self.agent_name(&lead);
        let token = format!("{root}:{lead}:{authority}:{:?}:{name:?}", self.desk.page());
        Some((token, name))
    }

    fn desk_open_available(&self) -> bool {
        !self.panels.active()
            && self.popup.pending_picker.is_none()
            && self.popup.deferred_slash.is_none()
    }

    fn desk_open(&mut self, page: Page, selected: Option<RowId>, nested: bool) {
        if !self.desk_open_available() {
            return;
        }
        let root = self.desk_root();
        // Directors can also be opened from a reader above a suspended Desk.
        let suspended = matches!(page, Page::Directors { .. }) && self.desk.page().is_some();
        if !nested || self.desk.root != root || !(self.desk_is_open() || suspended) {
            self.leave_project_prompt_page();
            let previous = self.desk.return_focus.unwrap_or(self.focus);
            self.desk.pages.clear();
            self.desk.return_focus = Some(previous);
        }
        self.desk.root = root;
        self.desk.pages.push((page, selected));
        self.desk.reset_render();
        self.chat_header.clear_buttons();
        self.project_layout_only();
        self.cancel_chat_intent();
        self.transcript_drag = None;
        self.clear_leader();
        // Retain the bound editor exactly as-is, including mode and caret.
        self.focus = Focus::Transcript;
        self.dirty = true;
    }

    pub(super) fn directors_open(&self) -> bool {
        self.desk_is_open() && matches!(self.desk.page(), Some(Page::Directors { .. }))
    }

    pub(super) fn open_directors(&mut self) {
        if self.leader.is_some() || self.directors_open() {
            return;
        }
        let roots: Arc<[_]> = self
            .director_roots()
            .into_iter()
            .map(|row| row.id.clone())
            .collect();
        let choice = self.desk_root().or_else(|| roots.first().cloned());
        self.desk_open(
            Page::Directors {
                roots,
                origin: self.focus,
                scroll: self.desk.scroll,
                warning: None,
            },
            choice.map(RowId::Director),
            true,
        );
    }

    pub(super) fn director_refusal(&mut self, reason: &'static str) {
        // Chat notices are hidden on a Desk page. Keep the choice and
        // explain the refusal in place until the owner moves or retries.
        if let Some((Page::Directors { warning, .. }, _)) = self.desk.pages.last_mut() {
            *warning = Some(reason);
            self.invalidate_desk_paint();
        }
    }

    pub(super) fn open_project_desk(&mut self) {
        let root = self.desk_root();
        if let Some(root) = &root {
            self.refresh_desk_updates(root);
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

    pub(super) fn dismiss_project_desk(&mut self) {
        self.close_desk();
        self.leave_project_command_target();
    }

    fn close_desk(&mut self) {
        self.leave_project_prompt_page();
        self.desk.pages.clear();
        self.desk.reset_render();
        self.chat_header.clear_buttons();
        if let Some(focus) = self.desk.return_focus.take() {
            self.focus = focus;
        }
        self.dirty = true;
    }

    pub(super) fn desk_back(&mut self) {
        self.leave_project_prompt_page();
        self.chat_header.clear_buttons();
        let previous = self.desk.pages.pop();
        self.desk.reset_render();
        if self.desk.pages.is_empty() {
            self.close_desk();
        } else if let Some((Page::Directors { origin, scroll, .. }, _)) = previous {
            self.focus = origin;
            self.desk.scroll = scroll;
        }
        self.dirty = true;
    }

    pub(super) fn leave_project_command_target(&mut self) {
        self.desk.chosen_for_command = None;
    }

    pub(super) fn desk_open_chat(&mut self, id: AgentId) {
        if self.desk_row_agent(&id).is_none() {
            return;
        }
        self.acknowledge_project_open(&id);
        self.close_desk();
        self.leave_project_command_target();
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

    pub(super) fn open_general_lead_link(&mut self, director: &AgentId, lead: AgentId) {
        if self.selected.as_ref() == Some(director) && self.desk_verified_lead(director, &lead) {
            self.desk_open_chat(lead);
        }
    }

    fn desk_requests(&self, root: &AgentId, lead: &AgentId) -> Vec<Row> {
        self.inbox
            .requests
            .iter()
            .filter_map(|req| {
                let branch = self.project_lead_for(root, &req.agent_id)?;
                if lead != &branch {
                    return None;
                }
                Some(Row::new(
                    RowId::Decision(req.id.clone()),
                    self.desk_agent_label(&req.agent_id, 20),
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
            || self.has_blocked_handoff(lead)
            || self.agents.iter().any(|r| {
                r.open_requests > 0 && self.project_lead_for(root, &r.id).as_ref() == Some(lead)
            })
    }

    fn desk_agent_label(&self, id: &AgentId, width: usize) -> String {
        self.agent_label(id, width)
    }

    fn desk_project_rows(&self, page: &Page) -> Vec<Row> {
        let root = self.desk.root.as_ref();
        let tree = self.chat_rows();
        let current = self.telemetry_current();
        let owner_requests: HashSet<_> = self
            .inbox
            .requests
            .iter()
            .map(|request| &request.agent_id)
            .collect();
        let descendants = if current {
            work_status::descendant_work(&tree, &owner_requests)
        } else {
            HashMap::new()
        };
        let branch_work = |id: &AgentId| descendants.get(id).copied().unwrap_or_default();
        let Some(root) = root else {
            return if *page == Page::Projects {
                tree.iter()
                    .filter(|r| r.root.is_none())
                    .map(|r| {
                        self.compact_chat_row(
                            r.row,
                            Vec::new(),
                            "Unrooted chat".into(),
                            BranchWork::Clear,
                            owner_requests.contains(&r.row.id),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
        };
        let choose = *page == Page::ChooseCommand;
        // Keep a stopped director visibly unresolved even after a review
        // is dismissed. The Desk heading already identifies its director.
        let general_status = (!choose)
            .then(|| self.desk_row_agent(root))
            .flatten()
            .filter(|row| matches!(row.lifecycle, Lifecycle::Interrupted { .. }));
        let general = Row::new(
            RowId::General(root.clone()),
            "General",
            general_status.map_or_else(|| self.agent_name(root), |_| "Interrupted".into()),
            "Owner and director conversation",
        );
        let mut rows = vec![if general_status.is_some() {
            general.with_badge_style(theme::ATTENTION)
        } else {
            general
        }];
        // chat_rows is parent-first in natural sibling order. Record the last
        // child on each *registered parent edge*, not the last row in a shared
        // workspace, so guides continue across intervening subtrees.
        let last_child: HashMap<_, _> = tree
            .iter()
            .filter(|member| member.root == Some(root))
            .filter_map(|member| Some((member.row.parent_id.as_ref()?, &member.row.id)))
            .collect();
        let mut branch = Vec::new();
        for member in &tree {
            let row = member.row;
            if member.root.is_none() && !choose {
                rows.push(self.compact_chat_row(
                    row,
                    Vec::new(),
                    "Unrooted chat".into(),
                    BranchWork::Clear,
                    owner_requests.contains(&row.id),
                ));
                continue;
            }
            if member.root != Some(root) || row.id == *root {
                continue;
            }
            let Some(lead) = self.project_lead_for(root, &row.id) else {
                continue;
            };
            if row.id != lead {
                if !choose
                    && self.desk.expanded.contains(&lead)
                    && let Some(parent) = &row.parent_id
                {
                    // Levels are relative to the director in chat_rows; a
                    // lead is top-level in Desk, so its first child has one edge.
                    branch.truncate(member.level.saturating_sub(2));
                    branch.push(last_child.get(parent).is_some_and(|last| *last != &row.id));
                    rows.push(self.compact_chat_row(
                        row,
                        branch.clone(),
                        format!("Reports to {}", self.agent_name(parent)),
                        branch_work(&row.id),
                        owner_requests.contains(&row.id),
                    ));
                }
                continue;
            }
            branch.clear();
            let name = self.desk_agent_label(&row.id, 24);
            let disclosure = if choose {
                Disclosure::Hidden
            } else if !last_child.contains_key(&lead) {
                Disclosure::Blank
            } else {
                Disclosure::Branch {
                    expanded: self.desk.expanded.contains(&lead),
                }
            };
            let needs = self.desk_branch_needs_owner(root, &lead);
            let update = self.desk_latest_update(&lead);
            let gap = self.project_history_incomplete(&lead);
            let has_update = update.is_some();
            let work = self.desk_work_status(row, branch_work(&row.id), needs || has_update || gap);
            let report_issue = work.report_issue() && !needs;
            let right = if report_issue {
                // A prior report remains in Updates. It must not obscure a
                // newer missing or blocked outcome on this project.
                &work.label
            } else {
                match (needs, has_update, gap) {
                    (true, true, _) => "Inbox · Update",
                    (true, false, _) => "Inbox",
                    (false, true, _) => "Update",
                    (false, false, true) => "History gap",
                    _ => &work.label,
                }
            };
            // Don't hide the gap when this row also carries an attention cue.
            let right = if gap && (needs || has_update || report_issue) {
                format!("{right} !")
            } else {
                right.to_owned()
            };
            let lead_draft = self.desk_chat_draft_present(&lead);
            let handler = self.desk_handler_badge(&lead);
            let mut detail = self.desk_handler_detail(&lead, &handler);
            if lead_draft {
                detail.push_str(" · Lead draft held");
            }
            if row.held > 0 {
                detail.push_str(&format!(" · {} held", row.held));
            }
            if gap {
                detail.push_str(" · History incomplete");
            }
            let stage = self.lightweight_stage_label(&lead);
            if let Some(stage) = stage {
                detail.push_str(" · ");
                detail.push_str(stage);
            }
            let work_detail = work.selection(row);
            let emphasis = work.emphasis();
            let state = if right != work.label && (emphasis || row.lifecycle != Lifecycle::Running)
            {
                work.label.clone()
            } else {
                work.qualifier(row)
            };
            let wrap_cue = !needs && !has_update && work.workspace_cue.is_some();
            let cue = self
                .desk_branch_request(root, &lead)
                .map(desk_request_cue)
                .or_else(|| {
                    self.has_blocked_handoff(&lead)
                        .then(|| "Blocked handoff · check Inbox".into())
                })
                .or_else(|| needs.then(|| "Open request · check Inbox".into()))
                .or(update)
                .or(work.workspace_cue)
                .or_else(|| {
                    row.last_activity
                        .as_ref()
                        .map(|last| preview_line(&last.summary))
                })
                .filter(|cue| !cue.is_empty() && cue != &right);
            rows.push(
                Row::new(RowId::Lead(lead), name, right, cue.unwrap_or_default())
                    .with_badge_style(
                        if needs || gap || report_issue || (emphasis && !has_update) {
                            surface::CONSEQUENCE
                        } else if has_update {
                            theme::ACCENT
                        } else {
                            theme::MUTED
                        },
                    )
                    .with_compact(
                        CompactRow {
                            disclosure,
                            handler: Some(handler),
                            draft: lead_draft,
                            held: row.held > 0,
                            extra_detail: lead_draft || row.held > 0 || gap || stage.is_some(),
                            state,
                            work_detail,
                            wrap_cue,
                            ..CompactRow::default()
                        },
                        detail,
                    ),
            );
        }
        rows
    }

    fn desk_work_status(
        &self,
        row: &AgentRow,
        branch_work: BranchWork,
        attention: bool,
    ) -> DeskWork {
        let current = self.telemetry_current();
        DeskWork::from_row(
            row,
            branch_work,
            current,
            self.authoritative_snapshot_received && !current,
            attention,
        )
    }

    fn compact_chat_row(
        &self,
        row: &AgentRow,
        branch: Vec<bool>,
        detail: String,
        branch_work: BranchWork,
        owner_request: bool,
    ) -> Row {
        let needs = row.open_requests > 0 || owner_request;
        let work = self.desk_work_status(row, branch_work, needs);
        let work_detail = work.selection(row);
        let emphasis = work.emphasis();
        let state = if needs {
            work.label.clone()
        } else {
            work.qualifier(row)
        };
        let wrap_cue = !needs && work.workspace_cue.is_some();
        let draft = self.desk_chat_draft_present(&row.id);
        let held = row.held > 0;
        let mut detail = detail;
        if draft {
            detail.push_str(" · Draft held");
        }
        if held {
            detail.push_str(&format!(" · {} held", row.held));
        }
        Row::new(
            RowId::Chat(row.id.clone()),
            self.desk_agent_label(&row.id, 24),
            if needs { "Inbox" } else { &work.label },
            self.inbox
                .requests
                .iter()
                .find(|request| request.agent_id == row.id)
                .map(desk_request_cue)
                .or_else(|| needs.then(|| "Open request · check Inbox".into()))
                .or(work.workspace_cue)
                .or_else(|| {
                    row.last_activity
                        .as_ref()
                        .map(|last| preview_line(&last.summary))
                })
                .unwrap_or_default(),
        )
        .with_badge_style(if needs || emphasis {
            surface::CONSEQUENCE
        } else {
            theme::MUTED
        })
        .with_compact(
            CompactRow {
                branch,
                draft,
                held,
                extra_detail: draft || held,
                state,
                work_detail,
                wrap_cue,
                ..CompactRow::default()
            },
            detail,
        )
    }

    fn director_row(&self, id: &AgentId) -> Row {
        let key = RowId::Director(id.clone());
        let Some(agent) = self
            .desk_row_agent(id)
            .filter(|row| row.role == Role::Director && row.parent_id.is_none())
        else {
            return Row::new(key, "Unavailable", "", "").with_badge_style(theme::ATTENTION);
        };
        let requests = self
            .inbox
            .requests
            .iter()
            .filter(|r| &r.agent_id == id)
            .count();
        let stale = self.authoritative_snapshot_received && !self.telemetry_current();
        let status = if stale {
            "Status unknown".into()
        } else {
            super::chat_details::session_status(agent)
        };
        let (badge, state, style) = if requests > 0 {
            (format!("Inbox {requests}"), status, theme::ATTENTION)
        } else {
            (
                status,
                String::new(),
                if stale {
                    theme::ATTENTION
                } else {
                    super::chat_header::project_status_style(agent)
                },
            )
        };
        let detail = match &agent.lifecycle {
            Lifecycle::Failed { message }
            | Lifecycle::Interrupted {
                reason: Some(message),
            } if !stale => safe_inline(message.lines().next().unwrap_or_default()),
            _ => String::new(),
        };
        Row::new(key, self.desk_agent_label(id, 24), badge, "")
            .with_badge_style(style)
            .with_compact(
                CompactRow {
                    state,
                    draft: self.desk_chat_draft_present(id),
                    extra_detail: !detail.is_empty(),
                    ..CompactRow::default()
                },
                detail,
            )
    }

    fn desk_rows(&self) -> Vec<Row> {
        match self.desk.page() {
            Some(Page::Directors { roots, .. }) => {
                roots.iter().map(|id| self.director_row(id)).collect()
            }
            Some(page @ (Page::Projects | Page::ChooseCommand)) => self.desk_project_rows(page),
            Some(Page::Overview(lead)) => self.desk_overview_rows(lead),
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
            RowId::Director(root) => {
                if self.director_root_for(&root).as_ref() == Some(&root) {
                    // Even the current director opens General, not a remembered descendant.
                    self.desk_open_chat(root);
                } else {
                    self.director_refusal("Director is no longer available");
                }
            }
            RowId::General(root) if page == Page::ChooseCommand => {
                let Some(current_root) = self.desk.root.clone().filter(|current| {
                    current == &root && self.desk_root().as_ref() == Some(current)
                }) else {
                    return;
                };
                self.close_desk();
                self.desk.chosen_for_command = Some(CommandTarget::General(current_root));
                self.finish_project_command_target();
            }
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
                self.desk.chosen_for_command = Some(CommandTarget::Project { root, lead });
                self.finish_project_command_target();
            }
            RowId::Lead(lead) => self.open_project_overview(lead),
            RowId::Report(lead, id) => self.desk_open_report(lead, id),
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
                    self.agent_name(&params.id),
                    super::held_recovery::recovered_input_copy(receipt)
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

    fn activate_desk_disclosure(&mut self, lead: AgentId, expand: bool, capacity: usize) {
        // The registry may change between paint and release. Require the same
        // main Desk lead, with a branch still in the state the owner pressed.
        if self.desk.page() != Some(&Page::Projects) {
            return;
        }
        let Some(index) = self.desk_rows().into_iter().position(|row| {
            matches!(&row.id, RowId::Lead(id) if *id == lead)
                && matches!(row.compact.map(|row| row.disclosure),
                    Some(Disclosure::Branch { expanded }) if expanded != expand)
        }) else {
            return;
        };
        if expand {
            self.desk.expanded.insert(lead.clone());
            // If the later highlight would scroll the just-opened branch
            // entirely off screen, anchor the Desk to the clicked lead.
            if self
                .desk_rows()
                .iter()
                .skip(index + capacity)
                .any(|row| Some(&row.id) == self.desk.selected())
            {
                self.desk.select(Some(RowId::Lead(lead)));
            }
        } else {
            self.desk.expanded.remove(&lead);
            // Keep the highlight unless it would be hidden by this collapse.
            if let (Some(RowId::Chat(id)), Some(root)) = (self.desk.selected(), &self.desk.root)
                && self.project_lead_for(root, id).as_ref() == Some(&lead)
            {
                self.desk.select(Some(RowId::Lead(lead)));
            }
        }
        self.invalidate_desk_paint();
    }

    fn activate_desk_action(&mut self, action: Action) {
        match action {
            Action::Row(id) => self.activate_desk_row(id),
            Action::Disclosure {
                lead,
                expand,
                capacity,
            } => self.activate_desk_disclosure(lead, expand, capacity),
            Action::Back => self.desk_back(),
            Action::ReportLead {
                report,
                acknowledge,
            } => {
                self.desk_open_report_lead(report, acknowledge);
            }
            Action::Acknowledge(report) => self.acknowledge_desk_report(report),
            Action::NewDirector if self.directors_open() => self.open_director_create(),
            Action::NewProject(root)
                if self.desk.root.as_ref() == Some(&root)
                    && self.desk.page() == Some(&Page::Projects) =>
            {
                self.open_project_prompt()
            }
            Action::ProjectPrompt(intent) => self.activate_project_prompt_action(intent),
            Action::ProjectMcp(root, visit) => self.activate_project_mcp_control(root, visit),
            Action::ProjectLaunch(root, visit, kind) => {
                self.activate_project_launch_control(root, visit, kind)
            }
            Action::ProjectRepository(root, visit) => {
                self.activate_project_repository_control(root, visit)
            }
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

    pub(super) fn handle_project_key(&mut self, key: KeyEvent) -> bool {
        if !self.desk_is_open() {
            return false;
        }
        if self.project_prompt_key(key) {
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
            if matches!(self.desk.page(), Some(Page::Report(_, _))) {
                self.desk.scroll = self.desk.scroll.saturating_add_signed(step);
                self.desk.update.cancel_advance();
                self.invalidate_desk_paint();
                return true;
            }
            let next = index
                .map_or(0, |index| index.saturating_add_signed(step))
                .min(rows.len().saturating_sub(1));
            self.desk.select(rows.get(next).map(|row| row.id.clone()));
        } else if matches!(key.code, KeyCode::Left | KeyCode::Right)
            && self.desk.page() == Some(&Page::Projects)
            && let Some(lead) = self.desk_context_target()
        {
            // Some terminals report a single arrow tap as Repeat. Setting the
            // branch state is idempotent; keep activation behind a fresh press.
            if key.code == KeyCode::Right {
                self.desk.expanded.insert(lead);
            } else {
                self.desk.expanded.remove(&lead);
                self.desk.select(Some(RowId::Lead(lead)));
            }
        } else if key.kind == KeyEventKind::Press {
            if self.directors_open()
                && matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('n'))
            {
                self.review_suffix_down = Some(key.code);
            }
            match key.code {
                KeyCode::Esc => self.desk_back(),
                KeyCode::Char('?') => self.help = true,
                KeyCode::Enter => {
                    // Directors uses an immutable order, so a quick j Enter
                    // still confirms the exact root without waiting for a draw.
                    if (self.desk.selection_visible || self.directors_open())
                        && let Some(id) = self.desk.selected().cloned()
                    {
                        self.activate_desk_row(id);
                    }
                }
                KeyCode::Char('n') if self.directors_open() => self.open_director_create(),
                KeyCode::Char('n') if self.desk.page() == Some(&Page::Projects) => {
                    self.open_project_prompt();
                    if self.project_prompt_page() {
                        self.review_suffix_down = Some(key.code);
                    }
                }
                KeyCode::Char('r')
                    if self.desk.page() == Some(&Page::Projects)
                        && self.project_rename_target().is_some() =>
                {
                    self.open_project_rename();
                }
                KeyCode::Char('a' | 'l') => self.handle_desk_report_key(key.code, Instant::now()),
                KeyCode::Char('s')
                    if self.desk.page() == Some(&Page::Updates) && self.desk.selection_visible =>
                {
                    if let Some(RowId::Report(lead, id)) = self.desk.selected().cloned() {
                        self.desk_open_report(lead, id);
                    }
                }
                _ => {}
            }
        }
        self.dirty = true;
        true
    }

    pub(super) fn desk_mouse(&mut self, kind: MouseEventKind, at: Position) {
        if self.chat_header.directors_hit(at) && self.chat_header_mouse(kind, at) {
            self.desk.press = None;
            return;
        }
        if self.project_draft_editor().is_some() && self.completion_popup_mouse(kind, at) {
            self.desk.press = None;
            return;
        }
        if let Some(delta) = super::mouse::wheel_delta(kind) {
            // A release after a wheel is not a click, even at a list boundary
            // or if the pointer left the pane before the wheel report.
            self.desk.press = None;
            if !self.desk.pane.contains(at) {
                return;
            }
            if matches!(self.desk.page(), Some(Page::Report(_, _))) {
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
                    if self.directors_open() {
                        // Pan with the choice; the next paint clamps at either edge.
                        self.desk.scroll = self.desk.scroll.saturating_add_signed(delta.signum());
                    }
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
            MouseEventKind::Drag(MouseButton::Left)
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => self.desk.press = None,
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(hit) = self
                    .desk
                    .press
                    .take()
                    .filter(|press| Some(press) == hit.as_ref())
                {
                    match &hit.action {
                        // Directors is a one-tap switcher. A drag, changed
                        // hit or wheel report has already disarmed the press.
                        Action::Row(RowId::Director(_)) => self.activate_desk_action(hit.action),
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

    pub(super) fn draw_project_desk(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
        has_navigation: bool,
    ) {
        frame.render_widget(Clear, area);
        self.hit_rects.transcript_hidden = true;
        self.desk.pane = area;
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
            Page::Directors { .. } => "Directors".to_owned(),
            Page::Projects => "Project desk".to_owned(),
            Page::Overview(lead) => format!("{} / Overview", self.agent_name(lead)),
            Page::Updates => "Updates".to_owned(),
            Page::Report(lead, _) => format!("Updates / {}", self.desk_agent_label(lead, 24)),
            Page::ChooseCommand => "Choose target for commands".to_owned(),
            Page::NewProject => "New project".into(),
            Page::RenameProject(..) => "Rename project".into(),
        };
        let standalone_heading =
            !has_navigation || !matches!(page, Page::Projects | Page::Directors { .. });
        if standalone_heading {
            let mut heading = take_rows(&mut area, 1);
            let back = surface::action("Esc", "back", theme::MUTED);
            if usize::from(heading.width) > title.width().min(10) + back.width() {
                let back_area = Rect::new(
                    heading.right() - back.width() as u16,
                    heading.y,
                    back.width() as u16,
                    1,
                );
                heading.width -= back_area.width + 1;
                surface::draw_row(frame, back_area, back);
                self.desk.hits.push(Hit {
                    area: back_area,
                    action: Action::Back,
                });
            }
            let title = if let Page::Report(lead, id) = &page
                && let Some(turn) = self.desk_report_turn(lead, id)
            {
                let prefix = "Updates / ";
                let suffix = format!(" · Turn {turn}");
                let room =
                    usize::from(heading.width).saturating_sub(prefix.width() + suffix.width());
                if room >= 4 {
                    format!("{prefix}{}{suffix}", self.desk_agent_label(lead, room))
                } else {
                    title
                }
            } else {
                title
            };
            surface::draw_row(frame, heading, surface::title(&title, theme::ACCENT));
        }
        if standalone_heading
            && area.height >= 10
            && !matches!(
                page,
                Page::Directors { .. } | Page::Updates | Page::Report(..) | Page::NewProject
            )
        {
            let deck = take_rows(&mut area, 1);
            let (label, scope) = match &page {
                Page::Projects => (
                    "General & projects",
                    self.desk
                        .root
                        .as_ref()
                        .map(|root| self.desk_agent_label(root, 20)),
                ),
                Page::Overview(lead) => ("Project", Some(self.desk_handler(lead))),
                Page::Directors { .. } | Page::Updates | Page::Report(..) => unreachable!(),
                Page::ChooseCommand => ("General or this director’s projects", None),
                Page::NewProject | Page::RenameProject(..) => ("Project details", None),
            };
            let mut spans = vec![Span::styled(label, theme::MUTED)];
            if let Some(scope) = scope {
                spans.push(Span::styled(" · ", theme::MUTED));
                spans.push(surface::literal(&scope, surface::CONSEQUENCE));
            }
            surface::draw_row(frame, deck, Line::from(spans));
        }
        if let Page::Directors {
            warning: Some(reason),
            ..
        } = &page
        {
            surface::draw_row(
                frame,
                take_rows(&mut area, 1),
                Line::styled(*reason, theme::ATTENTION),
            );
        }
        let foot_height =
            u16::from(area.height >= 4 && !matches!(page, Page::NewProject | Page::Overview(_)));
        let rename_height = u16::from(
            area.height >= 8
                && area.width >= 24
                && page == Page::Projects
                && self
                    .desk
                    .root
                    .as_ref()
                    .is_some_and(|root| self.lightweight_rename_context(root)),
        );
        let content_height = area.height - foot_height - rename_height;
        let content = take_rows(&mut area, content_height);
        let excerpt_painted = match &page {
            Page::NewProject | Page::RenameProject(..) => {
                self.draw_project_prompt(frame, content, &page);
                false
            }
            Page::Report(lead, id) => self.draw_desk_report(frame, content, lead, id),
            _ => {
                self.draw_desk_rows(frame, content, &page);
                false
            }
        };
        if rename_height > 0 {
            let rename = take_rows(&mut area, 1);
            if let Some((lead, revision)) = self.project_rename_target()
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
                Page::Projects | Page::Directors { .. } => {
                    self.draw_project_controls(frame, area, standalone_heading)
                }
                Page::Updates | Page::Report(_, _) => {
                    self.draw_desk_update_footer(frame, area, &page, excerpt_painted);
                }
                Page::ChooseCommand => {
                    self.desk_line(frame, area, "Enter actions", "", false, None)
                }
                Page::Overview(_) | Page::NewProject | Page::RenameProject(..) => {}
            }
        }
    }

    pub(super) fn paint_project_mcp_footer_hit(&mut self, area: Rect) {
        if let Some((params, visit)) = self.project_mcp_context() {
            self.desk.hits.push(Hit {
                area,
                action: Action::ProjectMcp(params.director_id, visit),
            });
        }
    }

    pub(super) fn finish_desk_paint(&mut self) {
        if self
            .desk
            .press
            .as_ref()
            .is_some_and(|press| !self.desk.hits.contains(press))
        {
            self.desk.press = None;
        }
    }

    fn draw_project_controls(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
        back_in_heading: bool,
    ) {
        // Keep only Back in the footer; Updates remains available from Space.
        if !back_in_heading {
            let label = if area.width >= 48 { "Esc back" } else { "Esc" };
            let width = label.width() as u16;
            if width <= area.width {
                let at = Rect::new(area.right() - width, area.y, width, 1);
                surface::draw_row(frame, at, Line::styled(label, theme::MUTED.bold()));
                self.desk.hits.push(Hit {
                    area: at,
                    action: Action::Back,
                });
                area.width = area.width.saturating_sub(width + 2);
            }
        }
        if self.desk.selection_visible
            && self.desk_resume_target().is_some()
            && self
                .agent_plan(super::operations::AgentOperation::Resume, false)
                .is_ok()
        {
            let hint = surface::action("Space a r", "resume director", theme::ACCENT);
            if hint.width() <= usize::from(area.width) {
                let used = area.width.min(hint.width() as u16 + 2);
                surface::draw_row(frame, area, hint);
                area.x += used;
                area.width -= used;
            }
        }
        let new = if self.directors_open() {
            Some((
                surface::action("n", "New director", theme::ACCENT),
                Action::NewDirector,
            ))
        } else if let Some(root) = self
            .desk
            .root
            .as_ref()
            .filter(|_| self.lightweight_project_available())
            && let Some((key, verb)) = self.project_prompt_entry_label(root).split_once(' ')
        {
            Some((
                surface::action(key, verb, theme::ACCENT),
                Action::NewProject(root.clone()),
            ))
        } else {
            None
        };
        if let Some((line, action)) = new
            && line.width() <= usize::from(area.width)
        {
            let at = Rect::new(area.x, area.y, line.width() as u16, 1);
            surface::draw_row(frame, at, line);
            self.desk.hits.push(Hit { area: at, action });
            let used = area.width.min(at.width + 2);
            area.x += used;
            area.width -= used;
        }
        let hint = surface::action("Enter", "open", theme::MUTED);
        if (!self.directors_open() || self.desk.selection_visible)
            && hint.width() <= usize::from(area.width)
        {
            surface::draw_row(frame, area, hint);
        }
    }

    fn draw_desk_rows(&mut self, frame: &mut Frame<'_>, mut area: Rect, page: &Page) {
        if let Page::Overview(lead) = page {
            self.draw_overview_notes(frame, &mut area, lead);
        }
        let rows = self.desk_rows();
        let compact_list = matches!(
            page,
            Page::Directors { .. } | Page::Projects | Page::ChooseCommand
        );
        let index = match self.desk.selected() {
            Some(id) => rows.iter().position(|row| &row.id == id),
            None => {
                if let Some((_, selection)) = self.desk.pages.last_mut() {
                    *selection = rows.first().map(|row| row.id.clone());
                }
                (!rows.is_empty()).then_some(0)
            }
        };
        let summary = index.filter(|_| area.height >= 9).map(|i| &rows[i]);
        let (show_detail, show_cue) = summary.map_or((false, false), |row| {
            if compact_list {
                (
                    row.compact
                        .as_ref()
                        .is_some_and(|compact| compact.extra_detail),
                    !row.subtitle.is_empty() && !matches!(row.id, RowId::General(_)),
                )
            } else {
                (false, false)
            }
        });
        let work_detail = summary.and_then(|row| {
            let detail = row.compact.as_ref()?.work_detail.as_ref()?;
            let (RowId::Lead(id) | RowId::Chat(id)) = &row.id else {
                return None;
            };
            let width = usize::from(area.width);
            let name_width = width.saturating_sub(detail.state.width() + 3);
            let mut state = Line::from(vec![
                surface::literal(&self.desk_agent_label(id, name_width), surface::CONSEQUENCE),
                Span::styled(" · ", theme::MUTED),
                surface::literal(&detail.state, surface::CONSEQUENCE),
            ]);
            if let Some(turn) = &detail.turn {
                let turn = surface::literal(turn, surface::CONSEQUENCE);
                if state.width() + 3 + turn.width() <= width {
                    state
                        .spans
                        .extend([Span::styled(" · ", theme::MUTED), turn]);
                } else {
                    return Some(vec![state, Line::from(turn)]);
                }
            }
            Some(vec![state])
        });
        let work_height = work_detail
            .as_ref()
            .map_or(0, |rows| rows.len().min(2) as u16);
        let wrapped_cue = summary
            .filter(|row| show_cue && row.compact.as_ref().is_some_and(|compact| compact.wrap_cue))
            .map(|row| {
                surface::rows(
                    [Line::from(surface::literal(&row.subtitle, theme::MUTED))],
                    area.width,
                )
            });
        let cue_height = wrapped_cue
            .as_ref()
            .map_or(u16::from(show_cue), |rows| rows.len().min(2) as u16);
        let summary_height = work_height + u16::from(show_detail) + cue_height;
        area.height -= summary_height;
        let summary_area = Rect::new(area.x, area.bottom(), area.width, summary_height);
        let overview = matches!(page, Page::Overview(_));
        let overview_details = overview && area.height >= 5;
        let row_height = if compact_list || area.height < 5 || overview {
            1
        } else {
            2
        };
        let capacity = usize::from(area.height / row_height);
        if capacity == 0 {
            return;
        }
        if let Some(index) = index {
            scroll_into_view(&mut self.desk.scroll, index, capacity);
        }
        if overview_details {
            self.desk.scroll = self.desk.scroll.min(rows.len().saturating_sub(1));
            if let Some(index) = index {
                while self.desk.scroll < index
                    && rows[self.desk.scroll..=index]
                        .iter()
                        .map(|row| 1 + usize::from(!row.subtitle.is_empty()))
                        .sum::<usize>()
                        > usize::from(area.height)
                {
                    self.desk.scroll += 1;
                }
            }
        } else {
            self.desk.scroll = self.desk.scroll.min(rows.len().saturating_sub(capacity));
        }
        for (i, row) in rows
            .iter()
            .enumerate()
            .skip(self.desk.scroll)
            .take(capacity)
        {
            if area.is_empty() {
                break;
            }
            let row_height = if overview_details && !row.subtitle.is_empty() {
                area.height.min(2)
            } else {
                row_height
            };
            let at = take_rows(&mut area, row_height);
            let selected = index == Some(i);
            self.desk.selection_visible |= selected;
            let head = Rect::new(at.x, at.y, at.width, 1);
            if let Some(compact) = &row.compact {
                self.draw_compact_desk_row(frame, head, row, compact, selected, capacity);
            } else {
                let title = format!("{} {}", if selected { "›" } else { " " }, row.title);
                let right = if overview && matches!(&row.id, RowId::Chat(_)) {
                    overview::overview_visible_status(head.width, &row.right)
                } else {
                    &row.right
                };
                let line = desk_columns(head.width, &title, right, row.right_style).0;
                draw_desk_note(
                    frame,
                    head,
                    if selected {
                        line.style(theme::HIGHLIGHT_BOLD)
                    } else {
                        line
                    },
                );
            }
            if row_height > 1 && !row.subtitle.is_empty() {
                let line = Line::styled(
                    format!("   {}", row.subtitle),
                    if row.right.contains("Inbox") || matches!(row.id, RowId::Decision(_)) {
                        theme::ATTENTION
                    } else {
                        theme::MUTED
                    },
                );
                draw_desk_note(frame, Rect::new(at.x, at.y + 1, at.width, 1), line);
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
            let mut summary_area = summary_area;
            if let Some(detail) = work_detail {
                frame.render_widget(
                    Paragraph::new(detail),
                    take_rows(&mut summary_area, work_height),
                );
            }
            if show_detail {
                draw_desk_note(
                    frame,
                    take_rows(&mut summary_area, 1),
                    Line::from(surface::literal(&row.detail, surface::CONSEQUENCE)),
                );
            }
            if let Some(cue) = wrapped_cue {
                frame.render_widget(Paragraph::new(cue), summary_area);
            } else if show_cue {
                draw_desk_note(
                    frame,
                    summary_area,
                    Line::from(surface::literal(&row.subtitle, theme::MUTED)),
                );
            }
        }
        if rows.is_empty() && !area.is_empty() && !matches!(page, Page::Overview(_)) {
            let empty = match page {
                Page::Updates => self.desk_updates_empty(),
                Page::Directors { .. } => "No directors yet.",
                Page::ChooseCommand => "Choose General or a verified project.",
                _ => "No chats here yet.",
            };
            frame.render_widget(Paragraph::new(empty).style(theme::MUTED), area);
        }
    }

    fn draw_compact_desk_row(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        row: &Row,
        compact: &CompactRow,
        selected: bool,
        capacity: usize,
    ) {
        let width = usize::from(area.width);
        let right = if row.right.width() <= width / 2 {
            &row.right
        } else {
            ""
        };
        let marker = if selected { "› " } else { "  " };
        let room =
            width.saturating_sub(marker.width() + right.width() + usize::from(!right.is_empty()));
        let title_floor = row.title.width().min(8);
        // Lead disclosures already occupy two cells. Indent the first child
        // beyond that disclosure so its *name*, not just its branch mark,
        // sits farther right than the parent's name.
        let indent = if compact.branch.is_empty() { "" } else { "  " };
        let branch = desk_branch_prefix(
            &compact.branch,
            room.saturating_sub(title_floor + indent.width())
                .min(width / 4),
        );
        let branch = format!("{indent}{branch}");
        let disclosure = compact.disclosure.label();
        let room = room.saturating_sub(branch.width() + disclosure.width());
        let mut spare = room.saturating_sub(title_floor);
        let mut cues = String::new();
        for (on, symbol) in [(compact.draft, '✎'), (compact.held, '⏸')] {
            let w = 1 + unicode_width::UnicodeWidthChar::width(symbol).unwrap_or(0);
            if on && spare >= w {
                cues.push(' ');
                cues.push(symbol);
                spare -= w;
            }
        }
        // Make room for a short inline handler and a separate attention
        // qualifier when possible. Never spend the handler minimum on the
        // qualifier: scope and status are different facts.
        let handler_min = match compact.handler {
            Some(HandlerBadge::Owner | HandlerBadge::Director(_)) => 6,
            Some(HandlerBadge::Unknown) => 4,
            None => 0,
        };
        let state = if !right.is_empty()
            && !compact.state.is_empty()
            && compact.state.width() + 3 + handler_min <= spare
        {
            format!("{} · ", compact.state)
        } else {
            String::new()
        };
        let handler_width = spare
            .saturating_sub(state.width())
            .saturating_sub(3)
            .min(if width >= 54 { 18 } else { 12 });
        let (handler, handler_style) = match &compact.handler {
            Some(HandlerBadge::Owner) if handler_width >= 3 => ("You".to_owned(), theme::OWNER),
            Some(HandlerBadge::Director(id)) if handler_width > 0 => {
                (self.desk_agent_label(id, handler_width), theme::OK)
            }
            Some(HandlerBadge::Unknown) if handler_width > 0 => {
                ("?".to_owned(), surface::CONSEQUENCE)
            }
            _ => (String::new(), Style::default()),
        };
        let handler = if handler.is_empty() {
            handler
        } else {
            format!(" · {handler}")
        };

        let id = match &row.id {
            RowId::Director(id) | RowId::Lead(id) | RowId::Chat(id) => id,
            _ => return,
        };
        let name = self.desk_agent_label(
            id,
            room.saturating_sub(cues.width() + handler.width() + state.width()),
        );
        let gap = room
            .saturating_sub(name.width() + handler.width() + cues.width() + state.width())
            + usize::from(!right.is_empty());
        let identity = if selected {
            theme::HIGHLIGHT_BOLD
        } else if matches!(row.id, RowId::Lead(_)) {
            surface::CONSEQUENCE
        } else {
            Style::default()
        };
        let disclosure_column = marker.width() + branch.width();
        let line = Line::from(vec![
            Span::styled(marker, theme::OWNER),
            Span::styled(branch, theme::MUTED),
            Span::styled(disclosure, theme::ACCENT),
            Span::styled(name, identity),
            Span::styled(handler, handler_style),
            Span::styled(cues, theme::MUTED),
            Span::raw(" ".repeat(gap)),
            Span::styled(state, surface::CONSEQUENCE),
            Span::styled(right.to_owned(), row.right_style),
        ]);
        draw_desk_note(frame, area, line);
        if let (RowId::Lead(lead), Disclosure::Branch { expanded }) = (&row.id, compact.disclosure)
            && disclosure_column < width
        {
            let x = area.x + disclosure_column as u16;
            // Precede the row hit, but claim only the painted glyph, not its
            // space padding or a truncation ellipsis on a tiny terminal.
            if frame.buffer_mut()[(x, area.y)].symbol() == disclosure.trim_end() {
                self.desk.hits.push(Hit {
                    area: Rect::new(x, area.y, 1, 1),
                    action: Action::Disclosure {
                        lead: lead.clone(),
                        expand: !expanded,
                        capacity,
                    },
                });
            }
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
        let (line, right_width) = desk_columns(area.width, left, right, theme::MUTED);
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
            let hit = if right_width == 0 {
                area
            } else {
                Rect::new(
                    area.right().saturating_sub(right_width),
                    area.y,
                    right_width,
                    1,
                )
            };
            self.desk.hits.push(Hit { area: hit, action });
        }
    }

    fn lightweight_rename_context(&self, root: &AgentId) -> bool {
        // Reserve space before recomputing the current frame’s painted row.
        match self.desk.page() {
            Some(Page::Projects) => self.desk.selected().is_some_and(|id| matches!(id, RowId::Lead(lead) if self.desk_verified_lead(root, lead) && self.desk_row_agent(lead).is_some_and(|r| r.lightweight_name_revision.is_some()))),
            _ => false,
        }
    }

    fn isolated_project_workers<'a>(
        &'a self,
        root: &AgentId,
        lead: &AgentId,
    ) -> impl Iterator<Item = &'a AgentRow> {
        let verified = self.desk_verified_lead(root, lead);
        let parent = self.desk_row_agent(lead);
        let lead = lead.clone();
        let root = root.clone();
        self.agents.iter().filter(move |worker| {
            verified
                && worker.role == Role::Worker
                && worker.parent_id.as_ref() == Some(&lead)
                && self.director_root_for(&worker.id).as_ref() == Some(&root)
                && worker.workspace_id.is_some()
                && super::review::original_implementation(worker, parent)
        })
    }

    pub(super) fn lightweight_stage_label(&self, id: &AgentId) -> Option<&'static str> {
        let row = self.desk_row_agent(id)?;
        row.lightweight_name_revision?;
        if super::workspace_header_label(row).is_some() {
            return None;
        }
        let root = self.director_root_for(id)?;
        Some(
            if self.isolated_project_workers(&root, id).next().is_some() {
                "Implementation · see Desk"
            } else {
                "Discussion · no workspace"
            },
        )
    }

    pub(super) fn desk_implementation_target(&self) -> Option<AgentId> {
        if self.desk_is_open() || self.has_explicit_command_target() || !self.has_addressed_chat() {
            return None;
        }
        let selected = self.selected.as_ref()?;
        let root = self.desk_root()?;
        let lead = self.desk_row_agent(selected)?.parent_id.as_ref()?;
        self.isolated_project_workers(&root, lead)
            .find(|worker| &worker.id == selected)
            .map(|worker| worker.id.clone())
    }

    fn desk_handler_badge(&self, id: &AgentId) -> HandlerBadge {
        match self.direct_ready_authority(id) {
            Some(a) if a.handler == ProjectHandler::Director => {
                HandlerBadge::Director(a.director_id)
            }
            Some(_) => HandlerBadge::Owner,
            None => HandlerBadge::Unknown,
        }
    }

    fn desk_handler(&self, id: &AgentId) -> String {
        self.desk_handler_detail(id, &self.desk_handler_badge(id))
    }

    fn desk_handler_detail(&self, id: &AgentId, badge: &HandlerBadge) -> String {
        match badge {
            HandlerBadge::Director(director) => {
                format!("{} handling", self.desk_agent_label(director, 21))
            }
            HandlerBadge::Owner => "You handling".into(),
            HandlerBadge::Unknown => self
                .direct_handler_label(id)
                .unwrap_or("Handler unverified")
                .into(),
        }
    }

    pub(super) fn desk_chat_draft_present(&self, id: &AgentId) -> bool {
        let bound = self.current_prompt_scope() == Some(DraftScope::Chat(id.clone()));
        (if bound {
            !self.editor.text().is_empty()
        } else {
            self.drafts
                .get(id)
                .is_some_and(|draft| !draft.editor.text().is_empty())
        }) || self.has_attachment_refs(id)
            || self.prompt_stashes.contains_key(id)
    }

    fn desk_authority_token(&self, lead: &AgentId) -> String {
        self.direct_ready_authority(lead).map_or_else(
            || "unverified".into(),
            |a| format!("{}:{:?}", a.revision, a.handler),
        )
    }
    fn open_desk_decision(&mut self, id: &RequestId) -> bool {
        self.open_request_by_id(id)
    }
}

fn desk_columns(width: u16, left: &str, right: &str, style: Style) -> (Line<'static>, u16) {
    let width = usize::from(width);
    let right = if right.width() <= width / 2 {
        right
    } else {
        ""
    };
    let right_width = right.width();
    let left = clip(
        left,
        width.saturating_sub(right_width + usize::from(right_width > 0)),
    );
    let gap = width.saturating_sub(left.width() + right_width);
    (
        Line::from(vec![
            Span::raw(left),
            Span::raw(" ".repeat(gap)),
            Span::styled(right.to_owned(), style),
        ]),
        right_width as u16,
    )
}

fn desk_branch_prefix(branch: &[bool], width: usize) -> String {
    let Some((&has_next, ancestors)) = branch.split_last() else {
        return String::new();
    };
    let mut prefix = String::new();
    if width == 0 {
        return prefix;
    }
    let keep = width.saturating_sub(2) / 2;
    let omitted = ancestors.len().saturating_sub(keep);
    let start = if omitted > 0 && width >= 4 {
        prefix.push_str("… ");
        omitted + 1
    } else {
        omitted
    };
    for &continues in &ancestors[start..] {
        prefix.push_str(if continues { "│ " } else { "  " });
    }
    prefix.push(if has_next { '├' } else { '└' });
    if width >= 2 {
        prefix.push(' ');
    }
    prefix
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
