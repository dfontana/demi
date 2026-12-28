use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::Lifecycle;
use demi_protocol::ids::{AgentId, RequestId, WorkspaceId};
use demi_render::{theme, wrap};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Paragraph};

use super::{App, Focus, TreeOperation, board, desk::OverviewRename, keys::StashTarget, surface};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaderMenu {
    Root,
    Chat,
    Project,
    Boards,
    Agent,
    Tree,
}

/// The scope shown at Space, not whatever recipient happens to be selected
/// when the last letter arrives. Exclude regularly changing usage/progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LeaderAnchor {
    focus: Focus,
    agent: Option<AgentId>,
    writer_address: Option<super::desk::DraftScope>,
    row: Option<TargetRow>,
    request: Option<RequestId>,
    desk: Option<String>,
    authority: Option<String>,
    project_direct: Option<super::direct::DirectScope>,
    overview_rename: Option<OverviewRename>,
    toggle_supported: bool,
    online: bool,
    watch_ready: bool,
    snapshot_inflight: bool,
    boundary: bool,
}

impl LeaderAnchor {
    pub(super) fn toggle_scope(&self) -> Option<&super::direct::DirectScope> {
        self.project_direct.as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TargetRow {
    name: String,
    parent: Option<AgentId>,
    project: Option<AgentId>,
    workspace: Option<WorkspaceId>,
    lifecycle: Lifecycle,
}

pub(super) struct LeaderState {
    pub(super) menu: LeaderMenu,
    pub(super) anchor: LeaderAnchor,
    pub(super) stash_target: Option<StashTarget>,
    pub(super) quiet_painted: bool,
    pub(super) session_plans: Vec<(
        LeaderAction,
        Result<super::key_integrations::SessionPlan, String>,
    )>,
    pub(super) notice: Option<String>,
    pub(super) scroll: u16,
    pub(super) hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentAction {
    Attach,
    Interrupt,
    Resume,
    Compact,
    Park,
    Wake,
    Kill,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaderAction {
    Open(LeaderMenu),
    Directors,
    Desk,
    Inbox,
    Updates,
    Issues,
    ToggleActivity,
    Quit,
    Identity,
    Model,
    Thinking,
    Mcp,
    Stash,
    Notice,
    Latest,
    LookAtLead,
    NewTopic,
    RenameOverview,
    StartProject,
    Repository,
    ToggleHandler,
    CheckHandler,
    Artifacts,
    Review,
    Workspace,
    Agent(AgentAction),
    Tree(TreeOperation),
    Board,
    RepoBoards,
}

impl LeaderAction {
    pub(super) fn is_lifecycle_suffix(self) -> bool {
        matches!(
            self,
            Self::Quit
                | Self::Agent(
                    AgentAction::Attach
                        | AgentAction::Interrupt
                        | AgentAction::Resume
                        | AgentAction::Park
                        | AgentAction::Wake
                        | AgentAction::Compact
                )
                | Self::Tree(
                    TreeOperation::Resume
                        | TreeOperation::Park
                        | TreeOperation::Unpark
                        | TreeOperation::Compact
                )
        )
    }
}

#[derive(Clone, Copy)]
pub(super) struct LeaderBinding {
    pub(super) key: char,
    pub(super) action: LeaderAction,
    label: &'static str,
}

impl LeaderBinding {
    const fn new(key: char, action: LeaderAction, label: &'static str) -> Self {
        Self { key, action, label }
    }
}

impl LeaderMenu {
    fn title(self) -> &'static str {
        match self {
            Self::Root => "Space · Leader",
            Self::Chat => "Space c · Chat",
            Self::Project => "Space p · Project",
            Self::Boards => "Space b · Boards",
            Self::Agent => "Space a · Agent",
            Self::Tree => "Space t · Tree",
        }
    }

    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::Root => "Space",
            Self::Chat => "c",
            Self::Project => "p",
            Self::Boards => "b",
            Self::Agent => "a",
            Self::Tree => "t",
        }
    }

    // The same table drives the visible commands and keyboard dispatch.
    pub(super) fn bindings(self) -> &'static [LeaderBinding] {
        use AgentAction as One;
        use LeaderAction as Action;
        use LeaderBinding as B;

        const ROOT: &[LeaderBinding] = &[
            B::new('w', Action::Desk, "Project desk"),
            B::new('n', Action::StartProject, "New project"),
            B::new('g', Action::Directors, "Directors"),
            B::new('i', Action::Inbox, "Inbox"),
            B::new('u', Action::Updates, "Updates"),
            B::new('l', Action::Issues, "Issues"),
            B::new('v', Action::ToggleActivity, "Show All"),
            B::new('c', Action::Open(LeaderMenu::Chat), "Chat ›"),
            B::new('p', Action::Open(LeaderMenu::Project), "Project ›"),
            B::new('b', Action::Open(LeaderMenu::Boards), "Boards ›"),
            B::new('a', Action::Open(LeaderMenu::Agent), "Agent ›"),
            B::new('t', Action::Open(LeaderMenu::Tree), "Tree ›"),
            B::new('q', Action::Quit, "Quit TUI"),
        ];
        const CHAT: &[LeaderBinding] = &[
            B::new('u', Action::Identity, "Identity & usage"),
            B::new('m', Action::Model, "Model"),
            B::new('t', Action::Thinking, "Thinking"),
            B::new('p', Action::Mcp, "MCP panel"),
            B::new('r', Action::Repository, "New project repository"),
            B::new('s', Action::Stash, "Stash / restore"),
            B::new('n', Action::Notice, "Last notice"),
            B::new('l', Action::Latest, "Jump to latest"),
        ];
        const PROJECT: &[LeaderBinding] = &[
            B::new('l', Action::LookAtLead, "Look at lead"),
            B::new('n', Action::NewTopic, "New discussion"),
            B::new('r', Action::RenameOverview, "Rename"),
            B::new('h', Action::ToggleHandler, "Project handler"),
            B::new('c', Action::CheckHandler, "Handler status"),
            B::new('a', Action::Artifacts, "Artifacts"),
            B::new('e', Action::Review, "External review"),
            B::new('w', Action::Workspace, "Workspace"),
        ];
        const BOARDS: &[LeaderBinding] = &[
            B::new('a', Action::Board, "Agent board"),
            B::new('r', Action::RepoBoards, "Repo boards"),
        ];
        const AGENT: &[LeaderBinding] = &[
            B::new('a', Action::Agent(One::Attach), "Attach to Pi"),
            B::new('x', Action::Agent(One::Interrupt), "Interrupt"),
            B::new('r', Action::Agent(One::Resume), "Resume"),
            B::new('c', Action::Agent(One::Compact), "Compact"),
            B::new('p', Action::Agent(One::Park), "Park"),
            B::new('w', Action::Agent(One::Wake), "Wake (no prompt)"),
            B::new('k', Action::Agent(One::Kill), "Kill…"),
            B::new('d', Action::Agent(One::Delete), "Delete…"),
        ];
        const TREE: &[LeaderBinding] = &[
            B::new('x', Action::Tree(TreeOperation::Interrupt), "Interrupt…"),
            B::new('r', Action::Tree(TreeOperation::Resume), "Resume eligible"),
            B::new('c', Action::Tree(TreeOperation::Compact), "Compact idle"),
            B::new('p', Action::Tree(TreeOperation::Park), "Park idle"),
            B::new('w', Action::Tree(TreeOperation::Unpark), "Wake parked"),
        ];
        match self {
            Self::Root => ROOT,
            Self::Chat => CHAT,
            Self::Project => PROJECT,
            Self::Boards => BOARDS,
            Self::Agent => AGENT,
            Self::Tree => TREE,
        }
    }
}

impl App {
    pub(super) fn leader_anchor(&self) -> LeaderAnchor {
        let project_direct = self.project_direct_scope();
        let row = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|row| &row.id == id));
        LeaderAnchor {
            focus: self.focus,
            agent: self.selected.clone(),
            writer_address: self.live_composer_address(),
            row: row.map(|row| TargetRow {
                name: row.name.clone(),
                parent: row.parent_id.clone(),
                project: row.workspace_project_lead.clone(),
                workspace: row.workspace_id.clone(),
                lifecycle: row.lifecycle.clone(),
            }),
            request: if self.focus == Focus::Inbox {
                self.key_inbox_request().map(|r| r.id.clone())
            } else {
                None
            },
            desk: self.key_desk_scope().map(|(token, _)| token),
            authority: self.key_direct_scope().map(|(token, _)| token),
            toggle_supported: project_direct
                .as_ref()
                .is_some_and(|s| self.toggle_supported(s.before.handler)),
            project_direct,
            overview_rename: self.overview_rename_target(),
            online: self.link.connected,
            watch_ready: self.link.state == super::Link::Up,
            snapshot_inflight: self.link.snapshot_inflight,
            boundary: self.global_shortcuts_available(),
        }
    }

    fn leader_scope_label(&self, menu: LeaderMenu, width: usize) -> String {
        let reserve = match menu {
            LeaderMenu::Tree => " + descendants".len(),
            LeaderMenu::Agent => " · one agent".len(),
            _ => "To ".len(),
        };
        let target = if menu == LeaderMenu::Agent && self.key_desk_is_open() {
            self.desk_resume_target().map(|row| &row.id)
        } else {
            self.selected.as_ref()
        };
        let name = target.map(|id| self.key_agent_label(id, width.saturating_sub(reserve)));
        if self.focus == Focus::Inbox {
            return "Inbox".into();
        }
        if matches!(self.focus, Focus::Board | Focus::Artifacts) {
            return self.help_context().0.into();
        }
        if matches!(menu, LeaderMenu::Root | LeaderMenu::Chat)
            && let Some(root) = self.project_prompt_root()
        {
            let prefix = "Under ";
            return format!(
                "{prefix}{}",
                self.key_agent_label(root, width.saturating_sub(prefix.len()))
            );
        }
        if menu == LeaderMenu::Project
            && let Some(root) = self.desk_general_command_target()
        {
            let prefix = "General · ";
            return format!(
                "{prefix}{}",
                self.key_agent_label(&root, width.saturating_sub(prefix.chars().count()))
            );
        }
        let desk = self
            .key_desk_scope()
            .map(|(_, label)| board::safe_inline(&label));
        match (menu, name) {
            (LeaderMenu::Project, _) => {
                let Some(lead) = self.key_project_target() else {
                    return "Choose a project".into();
                };
                let project = self.key_agent_label(&lead, width);
                let Some(handler) = self.key_project_handler_label(&lead) else {
                    return project;
                };
                let suffix = format!(" · {}", board::safe_inline(handler));
                // Keep the target legible; the binding already shows the direction.
                if Line::raw(project.as_str()).width() + Line::raw(suffix.as_str()).width() <= width
                {
                    format!("{project}{suffix}")
                } else {
                    project
                }
            }
            (LeaderMenu::Tree, Some(name)) => format!("{name} + descendants"),
            (LeaderMenu::Agent, Some(name)) => format!("{name} · one agent"),
            (LeaderMenu::Chat, Some(name)) => format!("To {name}"),
            (_, Some(name)) => desk.unwrap_or_else(|| format!("To {name}")),
            _ => "No recipient".into(),
        }
    }

    pub(super) fn draw_current_leader(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        if let Some(leader) = &mut self.leader {
            leader.quiet_painted = false;
        }
        let Some(leader) = &self.leader else {
            return;
        };
        let menu = leader.menu;
        let title = if menu == LeaderMenu::Project && self.desk_general_command_target().is_some() {
            "Space p · General"
        } else {
            menu.title()
        };
        let width = usize::from(area.width);
        if width == 0 || area.height < 3 {
            return;
        }
        let stale = leader.anchor != self.leader_anchor();
        let mut lines = Vec::new();
        let mut quiet_rows = 0;
        if stale {
            lines.push(Line::styled(
                "Context changed · no action taken",
                theme::ATTENTION,
            ));
        } else {
            let mut bindings: Vec<_> = menu
                .bindings()
                .iter()
                .copied()
                .filter(|binding| self.leader_action_visible(binding.action))
                .collect();
            if let Some(index) = bindings
                .iter()
                .position(|b| b.action == LeaderAction::ToggleHandler)
            {
                let binding = bindings.remove(index);
                if let Some(scope) = leader.anchor.toggle_scope() {
                    lines.push(self.leader_binding_line(binding));
                    if scope.live_handback && self.leader_action_available(binding.action) {
                        lines.push(Line::styled(
                            "Private replies and open decisions stay with you.",
                            surface::CONSEQUENCE,
                        ));
                    }
                    // "h" cannot commit until the entire action and its consequence
                    // (including wrapped rows) are in the painted menu.
                    quiet_rows = if width >= 24 {
                        surface::rows(lines.clone(), area.width).len()
                    } else {
                        0
                    };
                }
            }
            if let Some(hint) = &leader.hint {
                lines.push(Line::styled(hint.clone(), theme::ATTENTION));
            }
            // A named recipient should get a full row when the command and
            // name do not fit a narrow menu column.
            let discussion_fits_column = bindings
                .iter()
                .find(|b| b.action == LeaderAction::NewTopic)
                .is_none_or(|&b| self.leader_binding_line(b).width() <= width.div_ceil(2));
            let narrow_columns = if matches!(
                leader.anchor.overview_rename,
                Some(OverviewRename::Discussion(..))
            ) && menu == LeaderMenu::Project
            {
                2 * " r  Rename discussion".len()
            } else {
                40
            };
            if menu == LeaderMenu::Root && width >= 36 {
                let split = bindings.partition_point(|b| {
                    !matches!(b.action, LeaderAction::Open(_) | LeaderAction::Quit)
                });
                lines.push(two_columns(
                    Line::styled(" Go & view", theme::MUTED),
                    Line::styled(" Commands", theme::MUTED),
                    width,
                ));
                extend_columns(
                    &mut lines,
                    &bindings[..split],
                    &bindings[split..],
                    width,
                    |b| self.leader_binding_line(b),
                );
            } else if discussion_fits_column
                && ((width >= 64 && bindings.len() >= 5)
                    || (width >= narrow_columns && bindings.len() >= 8))
            {
                let (left, right) = bindings.split_at(bindings.len().div_ceil(2));
                extend_columns(&mut lines, left, right, width, |b| {
                    self.leader_binding_line(b)
                });
            } else {
                lines.extend(bindings.iter().map(|&b| self.leader_binding_line(b)));
            }
        }
        let common = [
            ("Esc", "cancel", theme::MUTED),
            ("?", "Keys", theme::ACCENT),
        ];
        let footer = if menu == LeaderMenu::Root || stale {
            surface::actions(&common)
        } else {
            surface::actions(&[("⌫", "back", theme::MUTED), common[0], common[1]])
        };
        let composer_top = self.hit_rects.input_rect.y.saturating_sub(area.y);
        let fit_above_input = composer_top > 0 && usize::from(composer_top) >= lines.len() + 3;
        let height_room = if fit_above_input {
            composer_top
        } else {
            area.height.saturating_sub(1).max(3).min(area.height)
        };
        let region = Rect {
            height: height_room,
            ..area
        };
        let label_width = width.saturating_sub(title.chars().count() + 2);
        let heading = panel_heading(title, self.leader_scope_label(menu, label_width), width);
        let used = draw_leader_panel(frame, region, heading, lines, footer, leader.scroll);
        self.hit_rects.leader = used.1;
        if let Some(leader) = &mut self.leader {
            leader.scroll = used.0;
            leader.quiet_painted = quiet_rows > 0 && used.0 == 0 && used.2 >= quiet_rows;
        }
    }

    fn leader_binding_line(&self, binding: LeaderBinding) -> Line<'static> {
        use LeaderAction as A;
        let enabled = self.leader_action_available(binding.action);
        let label = match binding.action {
            A::Latest if self.topic_id().is_some() => "Jump to latest in topic".into(),
            A::ToggleActivity if self.chat_all_activity() => "Show Quiet".into(),
            A::NewTopic => self
                .desk_project_target()
                .and_then(|lead| self.director_root_for(&lead))
                .map_or_else(
                    || binding.label.to_owned(),
                    |director| format!("Discuss with {}", self.key_agent_label(&director, 24)),
                ),
            A::Artifacts if self.key_general_artifacts_target().is_some() => {
                binding.label.to_owned()
            }
            A::Artifacts if self.key_artifacts_target() != self.key_project_target() => {
                self.key_artifacts_target().map_or_else(
                    || binding.label.to_owned(),
                    |id| format!("Artifacts · {}", self.agent_label(&id, 20)),
                )
            }
            A::Review | A::Workspace
                if self.key_workspace_target() != self.key_project_target() =>
            {
                self.key_workspace_target().map_or_else(
                    || binding.label.to_owned(),
                    |id| format!("{} · {}", binding.label, self.agent_label(&id, 20)),
                )
            }
            A::Agent(AgentAction::Resume) if self.key_desk_is_open() => "Resume director".into(),
            A::Agent(AgentAction::Attach)
                if self.selected.as_ref().is_some_and(|id| {
                    self.agents
                        .iter()
                        .any(|row| row.id == *id && row.lifecycle == Lifecycle::Attached)
                }) =>
            {
                "Rejoin Pi".into()
            }
            A::Board => self.key_board_target().map_or_else(
                || binding.label.to_owned(),
                |id| format!("Agent board · {}", self.agent_label(&id, 20)),
            ),
            A::Inbox if self.inbox_count() != 0 => {
                format!("Inbox {}", self.inbox_count())
            }
            A::Issues if self.issue_categories().count() > 0 => {
                format!("Issues {}", self.issue_categories().count())
            }
            A::ToggleHandler => self
                .leader
                .as_ref()
                .and_then(|leader| {
                    leader
                        .anchor
                        .toggle_scope()
                        .map(|scope| (scope, leader.anchor.toggle_supported))
                })
                .map_or_else(
                    || binding.label.to_owned(),
                    |(scope, supported)| {
                        if supported && scope.live_handback {
                            "Hand back · director reuses this context".into()
                        } else if supported {
                            scope.toggle_label().to_owned()
                        } else {
                            format!("{} · unavailable", scope.toggle_label())
                        }
                    },
                ),
            A::CheckHandler => self
                .key_project_status_label()
                .unwrap_or(binding.label)
                .into(),
            A::RenameOverview => match self.overview_rename_target() {
                Some(OverviewRename::Project(..)) => "Rename project".into(),
                Some(OverviewRename::Discussion(..)) => "Rename discussion".into(),
                None => binding.label.to_owned(),
            },
            A::Updates => match self.key_update_count() {
                Some(n) if n > 0 => format!("Updates {n}"),
                _ => binding.label.to_owned(),
            },
            _ => binding.label.to_owned(),
        };
        let accent = if !enabled {
            theme::MUTED
        } else if matches!(
            binding.action,
            A::Agent(AgentAction::Interrupt | AgentAction::Kill | AgentAction::Delete)
        ) {
            theme::ATTENTION
        } else {
            theme::ACCENT
        };
        Line::from(vec![
            Span::styled(format!(" {}  ", binding.key), accent),
            if enabled {
                Span::raw(label)
            } else {
                Span::styled(label, theme::MUTED)
            },
        ])
    }

    fn help_context(&self) -> (&'static str, &'static [(&'static str, &'static str)]) {
        if let Some(updates) = self.desk_updates_help() {
            return updates;
        }
        if let Some(prompt) = self.project_prompt_help() {
            return prompt;
        }
        if self.project_overview() {
            return (
                "Project Overview",
                &[
                    ("j k", "Select a row"),
                    ("Enter", "Open the selected row"),
                    ("Esc", "Back to Desk"),
                ],
            );
        }
        if self.choosing_command_target() {
            return (
                "Choose target",
                &[
                    ("j k", "Select a target"),
                    ("Enter", "Open target actions"),
                    ("Esc", "Back"),
                ],
            );
        }
        if self.key_desk_is_open() && self.director_topics_available() {
            return (
                "Project Desk",
                &[
                    ("j k", "Select a row"),
                    ("Enter", "Open the selected row"),
                    ("n", "New project"),
                    ("r", "Rename selected project"),
                    ("Esc", "Back"),
                ],
            );
        }
        if self.key_desk_is_open() {
            return (
                "Project Desk",
                &[
                    ("j k", "Select a row"),
                    ("Enter", "Open selected row"),
                    ("Esc", "Back"),
                ],
            );
        }
        match self.focus {
            Focus::Transcript if self.topic_read_only() => (
                "Legacy discussion · read only",
                &[
                    ("j k", "Scroll"),
                    ("p", "Load older exchanges"),
                    ("r", "Refresh history"),
                    ("Esc", "Back to Desk or Overview"),
                ],
            ),
            Focus::Transcript if self.topic_id().is_some() => (
                "Topic",
                &[
                    ("j k", "Scroll"),
                    ("p", "Load older exchanges"),
                    ("r", "Refresh history"),
                    ("Esc", "Back to Desk or Overview"),
                ],
            ),
            Focus::Transcript => (
                "Transcript",
                &[
                    ("j k", "Scroll"),
                    (", .", "Step through blocks"),
                    ("Enter", "Collapse / expand"),
                    ("Drag", "Select and copy"),
                    ("Ctrl+c", "Interrupt this agent"),
                ],
            ),
            Focus::Input if self.topic_id().is_some() => (
                "Topic composer",
                &[
                    ("v", "Editor Select"),
                    ("Ctrl+g", "Edit in $EDITOR"),
                    ("Ctrl+j", "Newline"),
                    ("Enter", "Send to this topic"),
                    ("Alt+⇧+s · Alt+Ctrl+s", "Stash / restore"),
                    ("/ · @", "Director controls / paths"),
                    ("Tab", "Complete / or @ when shown"),
                    ("Esc", "Leave current layer"),
                ],
            ),
            Focus::Input => (
                "Composer",
                &[
                    ("v", "Editor Select"),
                    ("Ctrl+g", "Edit in $EDITOR"),
                    ("Ctrl+j", "Newline"),
                    ("Enter", "Send · auto"),
                    ("Alt+Enter", "Follow-up"),
                    ("Alt+⇧+s · Alt+Ctrl+s", "Stash / restore"),
                    ("/ · @", "Commands / paths"),
                    ("Tab", "Complete / or @ when shown"),
                    ("Esc", "Leave current layer"),
                ],
            ),
            Focus::Directors | Focus::Projects => (
                "Chat navigation",
                &[
                    ("Enter", "Open focused switcher"),
                    ("Esc", "Back to transcript"),
                ],
            ),
            Focus::Inbox if self.handoff_detail_open() => (
                "Inbox handoff",
                &[
                    ("o", "Open lead without clearing"),
                    ("r", "Reply with a new message"),
                    ("d", "Review dismissal"),
                    ("j k", "Scroll handoff"),
                    ("Esc", "Back"),
                ],
            ),
            Focus::Inbox if self.inbox.detail_open => (
                "Inbox request",
                &[
                    ("j k", "Choose an answer"),
                    ("PgUp / PgDn", "Scroll question"),
                    ("Ctrl+x", "Decline request"),
                    ("Enter", "Reveal hidden selection first"),
                    ("Esc", "Back to Inbox"),
                ],
            ),
            Focus::Inbox => (
                "Inbox",
                &[
                    ("j k", "Select an item"),
                    ("Enter", "Reveal or review item"),
                    ("Esc", "Back to transcript"),
                ],
            ),
            Focus::Board => (
                "Boards",
                &[
                    ("j k", "Select or scroll"),
                    ("Enter", "Open selected thread"),
                    ("Ctrl+r", "Refresh"),
                    ("Esc", "Back"),
                ],
            ),
            Focus::Artifacts => (
                "Artifacts",
                &[
                    ("j k", "Select or scroll"),
                    ("Enter", "Open selected review on host"),
                    ("y", "Copy review URL"),
                    ("u", "Review Unpublish (when available)"),
                    ("Ctrl+r", "Refresh"),
                    ("Esc", "Back"),
                ],
            ),
        }
    }

    pub(super) fn draw_current_help(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let width = area.width.saturating_sub(2).min(68);
        let room = area.height - 2 * u16::from(area.height >= 7);
        let (context, keys) = self.help_context();
        let title = format!("? · {context}");
        if width < 6 || room < 5 {
            self.help_scroll = 0;
            draw_help_cue(frame, area, &title);
            return;
        }
        let mut entries = keys.to_vec();
        if self.topic_id().is_none()
            && !self.key_desk_is_open()
            && !matches!(self.focus, Focus::Board | Focus::Artifacts)
        {
            entries.push(("Tab / Shift+Tab", "Next / previous focus"));
        }
        let block = help_frame().padding(Padding::horizontal(1));
        let text_width = usize::from(block.inner(Rect::new(0, 0, width, room)).width);
        let lines = help_rows(&entries, text_width);
        let gap = u16::from(room >= 7);
        // Two border rows, a heading, a footer, and optional breathing room.
        let chrome = 4 + 2 * gap;
        let height = (lines.len() + usize::from(chrome)).min(usize::from(room)) as u16;
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let inner = block.inner(popup);
        // Clear a cell on either side as well, so a background rule or a
        // sliver of clipped text cannot run right into the frame.
        frame.render_widget(Clear, Rect::new(popup.x - 1, popup.y, width + 2, height));
        frame.render_widget(block, popup);

        let label_width = text_width.saturating_sub(title.chars().count() + 2);
        let heading = panel_heading(
            &title,
            self.leader_scope_label(LeaderMenu::Root, label_width),
            text_width,
        );
        surface::draw_row(frame, Rect { height: 1, ..inner }, heading);
        surface::draw_row(
            frame,
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            if !self.global_shortcuts_available() {
                surface::action("Esc", "back", theme::MUTED)
            } else if text_width < "Esc back · Space commands".chars().count() {
                surface::action("Space", "commands", theme::ACCENT)
            } else {
                surface::actions(&[
                    ("Esc", "back", theme::MUTED),
                    ("Space", "commands", theme::ACCENT),
                ])
            },
        );

        let body = Rect::new(inner.x, inner.y + 1 + gap, inner.width, height - chrome);
        let max_scroll = lines.len().saturating_sub(usize::from(body.height)) as u16;
        self.help_scroll = self.help_scroll.min(max_scroll);
        frame.render_widget(Paragraph::new(lines).scroll((self.help_scroll, 0)), body);
        if max_scroll > 0 {
            self.hit_rects.help = popup;
            self.hit_rects.help_rows = body.height;
        }
    }
}

fn help_frame() -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Thick)
        .border_style(theme::ACCENT.bold())
}

fn draw_help_cue(frame: &mut ratatui::Frame<'_>, area: Rect, title: &str) {
    if area.is_empty() {
        return;
    }
    // A resized terminal may not fit the body and footer, but it should
    // still show that help owns input (Esc still dismisses it).
    let height = area.height.min(3);
    let popup = Rect::new(
        area.x,
        area.y + (area.height - height) / 2,
        area.width,
        height,
    );
    frame.render_widget(Clear, popup);
    let mut row = popup;
    if popup.width >= 3 && height >= 3 {
        let block = help_frame();
        row = block.inner(popup);
        frame.render_widget(block, popup);
    }
    row.height = 1;
    surface::draw_row(
        frame,
        row,
        surface::title(if row.width < 3 { "?" } else { title }, theme::ACCENT),
    );
}

fn help_rows(entries: &[(&str, &str)], width: usize) -> Vec<Line<'static>> {
    // Keep room for descriptions on a phone. Long multi-key bindings can take
    // their own row instead of making the description column too narrow.
    let key_width = entries
        .iter()
        .map(|(key, _)| Line::raw(*key).width())
        .filter(|len| *len <= width / 3)
        .max()
        .unwrap_or(0);
    let mut rows = Vec::new();
    for &(key, what) in entries {
        let mut line = Line::from(Span::styled(key.to_owned(), theme::ACCENT.bold()));
        let len = line.width();
        if len > key_width {
            rows.extend(wrap::wrap_line(line, width));
            rows.extend(wrap::wrap_line(Line::raw(format!("  {what}")), width));
        } else {
            line.spans.push(Span::raw(" ".repeat(key_width + 2 - len)));
            line.spans.push(Span::raw(what.to_owned()));
            rows.extend(wrap::wrap_line_indent(line, width, Some(key_width + 2)));
        }
    }
    rows
}

fn extend_columns(
    lines: &mut Vec<Line<'static>>,
    left: &[LeaderBinding],
    right: &[LeaderBinding],
    width: usize,
    render: impl Fn(LeaderBinding) -> Line<'static>,
) {
    for row in 0..left.len().max(right.len()) {
        let column = |bindings: &[LeaderBinding]| {
            bindings.get(row).copied().map(&render).unwrap_or_default()
        };
        lines.push(two_columns(column(left), column(right), width));
    }
}

fn two_columns(left: Line<'static>, right: Line<'static>, width: usize) -> Line<'static> {
    let middle = width / 2;
    let left = wrap::truncate(left, middle);
    let gap = Span::raw(" ".repeat(middle.saturating_sub(left.width())));
    Line::from(
        left.spans
            .into_iter()
            .chain([gap])
            .chain(wrap::truncate(right, width - middle).spans)
            .collect::<Vec<_>>(),
    )
}

fn panel_heading(title: &str, scope: String, width: usize) -> Line<'static> {
    let mut title = wrap::truncate(surface::title(title, theme::ACCENT), width);
    let room = width.saturating_sub(title.width() + 2);
    if room > 0 && !scope.is_empty() {
        let scope = wrap::truncate(Line::styled(scope, theme::MUTED), room);
        let gap = width.saturating_sub(title.width() + scope.width());
        title.spans.push(Span::raw(" ".repeat(gap)));
        title.spans.extend(scope.spans);
    }
    title
}

fn draw_leader_panel(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    heading: Line<'static>,
    lines: Vec<Line<'static>>,
    footer: Line<'static>,
    scroll: u16,
) -> (u16, Rect, usize) {
    if area.width == 0 || area.height < 3 {
        return (0, Rect::default(), 0);
    }
    let lines = surface::rows(lines, area.width);
    let separator = u16::from(area.height >= 5);
    let height = (lines.len() + 2 + usize::from(separator)).min(area.height.into()) as u16;
    let above = area.height - height;
    let popup = Rect::new(area.x, area.y + above, area.width, height);
    let mut inner = surface::sheet(frame, popup, heading, separator > 0);
    inner.height -= 1;
    surface::draw_row(
        frame,
        Rect::new(popup.x, inner.bottom(), popup.width, 1),
        footer,
    );
    let max_scroll = lines.len().saturating_sub(usize::from(inner.height)) as u16;
    let scroll = scroll.min(max_scroll);
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), inner);
    (
        scroll,
        if max_scroll > 0 {
            popup
        } else {
            Rect::default()
        },
        usize::from(inner.height),
    )
}

pub(super) fn help_key_press(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
        && key.code == KeyCode::Char('?')
}
