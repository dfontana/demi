//! Review removal against the exact stopped agent and registered workspace
//! membership. File deletion is a separate decision, never a prefix action.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, Lifecycle, Role};
use demi_protocol::history::{RemoveResult, RemoveWorkspace};
use demi_protocol::ids::{AgentId, WorkspaceId};
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::board::safe_inline;
use super::message::{RecoveryOrigin, Severity};
use super::surface;
use super::tree::lifecycle_name;
use super::{App, NO_AGENT_SELECTED, OperationError, OperationResult};
use crate::worker::Work;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoveChoice {
    Keep,
    Forget,
    Delete,
}

impl RemoveChoice {
    pub(crate) const fn workspace(self) -> RemoveWorkspace {
        match self {
            Self::Keep => RemoveWorkspace::Keep,
            Self::Forget => RemoveWorkspace::ForgetKeepDir,
            Self::Delete => RemoveWorkspace::Forget,
        }
    }
}

pub(super) struct RemoveDialog {
    id: AgentId,
    name: String,
    hidden: bool,
    stage: Stage,
}

impl RemoveDialog {
    pub(super) fn owns_pending(&self, id: &AgentId) -> bool {
        !self.hidden && &self.id == id && matches!(self.stage, Stage::Pending(..))
    }

    pub(super) fn is_visible(&self) -> bool {
        !self.hidden
    }

    pub(super) fn clear_hits(&mut self) {
        if let Stage::Review { visible, .. } = &mut self.stage {
            *visible = false;
        }
    }
}

#[derive(PartialEq, Eq)]
struct RemovePlan {
    lifecycle: Lifecycle,
    draft_revision: Option<u64>,
    primary: Option<AgentId>,
    parent: Option<AgentId>,
    workspace: Option<WorkspaceId>,
    creator: Option<AgentId>,
    cwd: std::path::PathBuf,
    jj: Option<String>,
    stale: bool,
    users: Vec<String>,
    unavailable: [Option<&'static str>; 3],
}

impl RemovePlan {
    fn lines(&self, id: &AgentId, name: &str, files: bool) -> Vec<Line<'static>> {
        let mut lines = vec![
            surface::field(
                "Agent",
                &format!("{name} · {}", lifecycle_name(&self.lifecycle)),
            ),
            surface::field("Agent ID", &id.0),
            "Remove the agent record and Demi logs.".into(),
        ];
        if self.draft_revision.is_some() {
            lines.push(Line::styled(
                "Discard local drafts and stash for this chat.",
                surface::CONSEQUENCE,
            ));
        }
        if files {
            lines.push(Line::styled(
                "Permanently delete eligible Demi-owned workspace files and its disposable cache.",
                surface::CONSEQUENCE,
            ));
            lines.push("The daemon verifies ownership and other users.".into());
        }
        if let Some(id) = &self.workspace {
            let creator = self.creator.as_ref().map_or("unknown", |id| id.0.as_str());
            lines.push(surface::field(
                "Workspace",
                &format!("{} · {} other registered users", id.0, self.users.len()),
            ));
            lines.push(surface::field("Creator ID", creator));
            if let Some(jj) = &self.jj {
                lines.push(surface::field(
                    "JJ",
                    &format!("{jj}@{}", if self.stale { " · stale" } else { "" }),
                ));
            }
            lines.push(surface::field(
                "Agent directory",
                &self.cwd.display().to_string(),
            ));
        } else {
            lines.push("No Demi workspace. Files stay.".into());
        }
        lines
    }
}

enum Stage {
    Review {
        plan: RemovePlan,
        files: bool,
        visible: bool,
    },
    Pending(RemovePlan, RemoveChoice),
    Done {
        ok: bool,
        lines: Vec<String>,
        scroll: u16,
    },
}

impl App {
    pub(super) fn open_remove(&mut self) {
        if self
            .remove
            .as_ref()
            .is_some_and(|d| matches!(d.stage, Stage::Pending(..)))
        {
            self.notice(Severity::Info, "A deletion is already awaiting a receipt");
            return;
        }
        let Some(row) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|row| &row.id == id))
        else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        };
        match self.remove_plan(row) {
            Ok(plan) => {
                self.remove = Some(RemoveDialog {
                    id: row.id.clone(),
                    name: row.name.clone(),
                    hidden: false,
                    stage: Stage::Review {
                        plan,
                        files: false,
                        visible: false,
                    },
                });
                self.dirty = true;
            }
            Err(reason) => self.notice(Severity::Warning, reason),
        }
    }

    fn remove_plan(&self, row: &AgentRow) -> Result<RemovePlan, String> {
        let name = safe_inline(&row.name);
        self.session_snapshot_ready()?;
        if row.role == Role::Director {
            if row.parent_id.is_some() || row.depth != 0 || self.primary_director_id.is_none() {
                return Err("Cannot verify that this is a removable peer director".into());
            }
            if self.primary_director_id.as_ref() == Some(&row.id) {
                return Err(format!(
                    "Cannot delete {name}: primary director. Use `demi agent director recreate` to preserve its history."
                ));
            }
        }
        if matches!(
            row.lifecycle,
            Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Running | Lifecycle::Attached
        ) {
            return Err(format!(
                "Cannot delete {name}: {}. Stop this agent first.",
                row.lifecycle.as_str()
            ));
        }
        if self
            .agents
            .iter()
            .any(|a| a.parent_id.as_ref() == Some(&row.id))
        {
            return Err(format!("Cannot delete {name}: it still has children"));
        }
        let mut users: Vec<_> = self
            .agents
            .iter()
            .filter(|a| {
                a.id != row.id && row.workspace_id.is_some() && a.workspace_id == row.workspace_id
            })
            .map(|a| a.id.0.clone())
            .collect();
        users.sort();
        let workspace_check = if row.workspace_id.is_none() {
            Some("no Demi workspace")
        } else if row.workspace_creator.as_ref() != Some(&row.id) {
            Some("not the recorded workspace creator")
        } else if !users.is_empty() {
            Some("other agents use this workspace")
        } else {
            None
        };
        let mut unavailable = [None, workspace_check, workspace_check];
        if row.jj_workspace.is_none() && unavailable[1].is_none() {
            unavailable[1] = Some("no live JJ registration");
        }
        if row.jj_workspace.is_some()
            && row.workspace_creator.as_ref() == Some(&row.id)
            && row
                .workspace_project_lead
                .as_ref()
                .is_some_and(|lead| lead != &row.id)
        {
            unavailable[0] = Some("fold this descendant's work and delete its workspace");
            unavailable[1] = unavailable[0];
        }
        Ok(RemovePlan {
            lifecycle: row.lifecycle.clone(),
            draft_revision: self.remove_draft_revision(&row.id),
            parent: row.parent_id.clone(),
            primary: if row.role == Role::Director {
                self.primary_director_id.clone()
            } else {
                None
            },
            workspace: row.workspace_id.clone(),
            creator: row.workspace_creator.clone(),
            cwd: row.cwd.clone(),
            jj: row.jj_workspace.clone(),
            stale: row.workspace_stale,
            users,
            unavailable,
        })
    }

    fn remove_draft_revision(&self, id: &AgentId) -> Option<u64> {
        if !self.desk_chat_draft_present(id) {
            return None;
        }
        if self.editor_agent.as_ref() == Some(id) {
            Some(self.editor_revision)
        } else {
            self.drafts.get(id).map(|draft| draft.revision)
        }
    }

    fn remove_review_current(&self, dialog: &RemoveDialog, plan: &RemovePlan) -> bool {
        self.selected.as_ref() == Some(&dialog.id)
            && self
                .agents
                .iter()
                .find(|row| row.id == dialog.id && row.name == dialog.name)
                .is_some_and(|row| self.remove_plan(row).as_ref() == Ok(plan))
    }

    pub(super) fn allow_remove_dispatch(&mut self, work: &Work) -> bool {
        let Work::Remove { id, choice } = work else {
            return true;
        };
        if self.remove.as_ref().is_some_and(|dialog| {
            dialog.id == *id
                && matches!(&dialog.stage, Stage::Pending(plan, selected)
                if selected == choice && self.remove_review_current(dialog, plan))
        }) {
            return true;
        }
        self.removed(
            id,
            *choice,
            Err(OperationError::NotAttempted(
                "Selection, state or workspace scope changed. Review again.".into(),
            )),
        );
        false
    }

    pub(super) fn route_remove_dialog(&mut self, key: KeyEvent) -> bool {
        let Some(mut dialog) = self.remove.take() else {
            return false;
        };
        self.dirty = true;
        let modified_delete =
            key.code == KeyCode::Char('D') && key.modifiers == KeyModifiers::SHIFT;
        if key.kind == KeyEventKind::Release || (!key.modifiers.is_empty() && !modified_delete) {
            self.remove = Some(dialog);
            return true;
        }
        if let Stage::Review { plan, .. } = &dialog.stage
            && !self.remove_review_current(&dialog, plan)
        {
            self.notice(Severity::Warning, "Selection, state or workspace scope changed; reopen Delete to review. Nothing was sent.");
            return true;
        }
        match &mut dialog.stage {
            Stage::Review { .. } if key.kind != KeyEventKind::Press => {}
            Stage::Review { files, visible, .. } if key.code == KeyCode::Esc => {
                if !*files {
                    return true;
                }
                *files = false;
                *visible = false;
            }
            Stage::Review {
                plan,
                files,
                visible,
            } if *visible && !self.mutation_pending() => {
                let choice = match (*files, key.code) {
                    (true, KeyCode::Enter) if plan.unavailable[2].is_none() => {
                        Some(RemoveChoice::Delete)
                    }
                    (false, KeyCode::Enter | KeyCode::Char('k'))
                        if plan.unavailable[0].is_none() =>
                    {
                        Some(RemoveChoice::Keep)
                    }
                    (false, KeyCode::Char('f')) if plan.unavailable[1].is_none() => {
                        Some(RemoveChoice::Forget)
                    }
                    (false, KeyCode::Char('D')) if plan.unavailable[2].is_none() => {
                        *files = true;
                        *visible = false;
                        None
                    }
                    _ => None,
                };
                if let Some(choice) = choice {
                    let id = dialog.id.clone();
                    if self.queue(Work::Remove { id, choice }) {
                        let Stage::Review { plan, .. } = dialog.stage else {
                            unreachable!()
                        };
                        dialog.stage = Stage::Pending(plan, choice);
                    }
                }
            }
            Stage::Pending(..) if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc => {
                dialog.hidden = true;
            }
            Stage::Done { scroll, .. } => match key.code {
                KeyCode::Char('j') | KeyCode::Down => *scroll = scroll.saturating_add(1),
                KeyCode::Char('k') | KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::Enter | KeyCode::Esc if key.kind == KeyEventKind::Press => return true,
                _ => {}
            },
            _ => {}
        }
        self.remove = Some(dialog);
        true
    }

    pub(super) fn removed(
        &mut self,
        id: &AgentId,
        choice: RemoveChoice,
        result: OperationResult<RemoveResult>,
    ) {
        self.clear_mutation_progress();
        let name = self
            .remove
            .as_ref()
            .filter(|d| d.id == *id)
            .map_or_else(|| self.agent_name(id), |d| d.name.clone());
        let shown = safe_inline(&name);
        let ok = result.is_ok();
        // RowRemoved may already have switched to General. Only a positive
        // receipt for the reviewed draft can discard it, never a newer edit.
        if ok
            && let Some(dialog) = &self.remove
            && dialog.id == *id
            && let Stage::Pending(plan, selected) = &dialog.stage
            && *selected == choice
            && let Some(revision) = plan.draft_revision
            && self.remove_draft_revision(id) == Some(revision)
        {
            self.clear_chat_revision(id, revision);
            self.prompt_stashes.remove(id);
            self.discard_removed_chat_attachments(id);
        }
        let unconfirmed = matches!(result, Err(OperationError::Unconfirmed(_)));
        let lines = match result {
            Err(OperationError::NotAttempted(error)) => vec![format!(
                "Delete {shown} not attempted: {}",
                safe_inline(&error)
            )],
            Err(OperationError::Refused(error)) => {
                vec![format!("{shown} was not deleted."), safe_inline(&error)]
            }
            Err(OperationError::Unconfirmed(error)) => {
                let title = format!("Delete {shown} not confirmed");
                let error = safe_inline(&error);
                let check = "Inspect its registration and workspace before trying again. Demi did not retry.";
                self.recovery(
                    RecoveryOrigin::Mutation("remove", id.clone()),
                    Severity::Error,
                    title.clone(),
                    format!("{error}. {check}"),
                );
                vec![format!("{title}: {error}"), check.into()]
            }
            Ok(result) => vec![
                format!("Deleted {shown}."),
                workspace_receipt(choice, &result),
            ],
        };
        if self
            .remove
            .as_ref()
            .is_some_and(|dialog| dialog.id == *id && dialog.hidden)
        {
            self.remove = None;
            let severity = if ok {
                Severity::Info
            } else {
                Severity::Warning
            };
            self.notice_detail(severity, lines[0].clone(), lines[1..].join("\n"));
            if unconfirmed {
                self.link_notice_to_latest_issue();
            }
            return;
        }
        self.remove = Some(RemoveDialog {
            id: id.clone(),
            name,
            hidden: false,
            stage: Stage::Done {
                ok,
                lines,
                scroll: 0,
            },
        });
        self.dirty = true;
    }

    pub(super) fn scroll_remove_result(&mut self, delta: i16) {
        if let Some(RemoveDialog {
            stage: Stage::Done { scroll, .. },
            ..
        }) = &mut self.remove
        {
            *scroll = scroll.saturating_add_signed(delta);
            self.dirty = true;
        }
    }

    pub(super) fn remove_dialog_swallows_pointer(&mut self, click: bool) -> bool {
        if click
            && self
                .remove
                .as_ref()
                .is_some_and(|dialog| matches!(dialog.stage, Stage::Done { .. }))
        {
            self.remove = None;
            self.dirty = true;
            return true;
        }
        self.remove.as_ref().is_some_and(RemoveDialog::is_visible)
    }

    pub(super) fn draw_remove(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let blocked = self.mutation_pending();
        if let Some(dialog) = &self.remove
            && let Stage::Review { plan, .. } = &dialog.stage
            && !self.remove_review_current(dialog, plan)
        {
            self.remove = None;
            self.notice(Severity::Warning, "Delete scope changed. Nothing was sent.");
            return;
        }
        let Some(name) = self
            .remove
            .as_ref()
            .filter(|dialog| dialog.is_visible())
            .map(|dialog| self.operation_label(&dialog.id, 24))
        else {
            return;
        };
        let dialog = self.remove.as_mut().expect("remove view");
        dialog.clear_hits();
        let mut visible_choice = None;
        let mut receipt_scroll = None;
        let mut options = Vec::new();
        let (title, deck, lines, footer) = match &mut dialog.stage {
            Stage::Review {
                plan,
                files,
                visible,
            } => {
                visible_choice = Some(visible);
                let lines = plan.lines(&dialog.id, &name, *files);
                let footer = if blocked {
                    surface::action("Esc", "cancel · current command pending", theme::MUTED)
                } else if *files {
                    surface::actions(&[
                        ("Enter", "delete files", theme::ERROR),
                        ("Esc", "back", theme::MUTED),
                    ])
                } else {
                    let skip = match plan.unavailable {
                        [Some(keep), Some(forget), _] if keep == forget => {
                            options.push(surface::field("Keep / Forget unavailable", keep));
                            2
                        }
                        _ => 0,
                    };
                    for ((key, label, style), unavailable) in [
                        ("Enter/k", "Keep workspace", theme::ACCENT),
                        ("f", "Forget workspace; keep files", theme::ACCENT),
                        ("D", "Review file deletion…", theme::ERROR),
                    ]
                    .into_iter()
                    .zip(plan.unavailable)
                    .skip(skip)
                    {
                        options.push(match unavailable {
                            Some(reason) => {
                                Line::styled(format!("{label} unavailable: {reason}"), theme::MUTED)
                            }
                            None => surface::action(key, label, style),
                        });
                    }
                    surface::action("Esc", "cancel", theme::MUTED)
                };
                (
                    if *files {
                        surface::title("Delete files?", theme::ERROR)
                    } else {
                        surface::title("Delete agent?", theme::ERROR)
                    },
                    if *files {
                        "File deletion · cannot be undone"
                    } else {
                        "Agent record and workspace"
                    },
                    lines,
                    footer,
                )
            }
            Stage::Pending(_, _) => (
                surface::title("Delete agent", theme::ACCENT),
                "Requested · do not resubmit",
                vec![surface::field("Awaiting receipt", &name)],
                surface::action("Esc", "hide · deletion continues", theme::MUTED),
            ),
            Stage::Done { ok, lines, scroll } => {
                receipt_scroll = Some(scroll);
                let (title, style) = if *ok {
                    ("Delete receipt", theme::OK)
                } else {
                    ("Delete not completed", theme::ERROR)
                };
                (
                    surface::title(title, style),
                    if *ok {
                        "Confirmed outcome"
                    } else {
                        "Status and evidence"
                    },
                    lines
                        .iter()
                        .enumerate()
                        .map(|(index, line)| {
                            Line::from(surface::literal(
                                line,
                                if index == 0 {
                                    style
                                } else {
                                    Default::default()
                                },
                            ))
                        })
                        .collect(),
                    surface::actions(&[
                        ("Esc", "close", theme::MUTED),
                        ("↑/↓", "scroll", theme::MUTED),
                    ]),
                )
            }
        };
        let body =
            surface::sheet_with_deck(frame, area, title, Some(Line::styled(deck, theme::MUTED)));
        if body.is_empty() {
            return;
        }
        let content = Rect::new(body.x, body.y, body.width, body.height.saturating_sub(1));
        let lines = surface::rows(lines, content.width);
        let options = surface::rows(options, content.width);
        let needed = lines.len() + options.len();
        let fits =
            needed <= usize::from(content.height) && footer.width() <= usize::from(body.width);
        if let Some(visible) = visible_choice {
            *visible = fits && !blocked;
            if !fits {
                surface::draw_row(
                    frame,
                    Rect { height: 1, ..body },
                    Line::styled("Resize or Esc to cancel", surface::CONSEQUENCE),
                );
                return;
            }
        }
        let scroll = receipt_scroll.map_or(0, |scroll| {
            let max = lines
                .len()
                .saturating_sub(content.height.into())
                .min(usize::from(u16::MAX)) as u16;
            *scroll = (*scroll).min(max);
            if max > 0 {
                self.hit_rects.remove_result = content;
            }
            *scroll
        });
        if !options.is_empty() {
            // Choices sit together next to the controls. In a tight pane, omit
            // the heading and gutter before ever clipping scope or decisions.
            let options_height = options.len() as u16;
            let at = Rect::new(
                content.x,
                content.bottom() - options_height,
                content.width,
                options_height,
            );
            frame.render_widget(
                Paragraph::new(lines),
                Rect {
                    height: content.height - options_height,
                    ..content
                },
            );
            if usize::from(content.height) >= needed + 2 {
                surface::draw_row(
                    frame,
                    Rect::new(at.x, at.y - 1, at.width, 1),
                    surface::title("Workspace choices", theme::ACCENT),
                );
            }
            frame.render_widget(Paragraph::new(options), at);
        } else {
            frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), content);
        }
        surface::draw_row(
            frame,
            Rect::new(body.x, body.bottom() - 1, body.width, 1),
            footer,
        );
    }
}

fn workspace_receipt(choice: RemoveChoice, result: &RemoveResult) -> String {
    let Some(path) = &result.workspace_path else {
        return if result.workspace_id.is_none() {
            "No Demi workspace. Files kept.".into()
        } else {
            "No workspace directory was reported by the removal receipt.".into()
        };
    };
    let path = safe_inline(&path.display().to_string());
    match (choice, result.workspace_forgotten) {
        (RemoveChoice::Delete, true) => {
            format!("Workspace forgotten; directory removed or already absent at {path}.")
        }
        (RemoveChoice::Forget, true) => format!("Workspace forgotten; files kept at {path}."),
        (RemoveChoice::Keep, true) => {
            format!("Workspace was already forgotten; files left at {path}.")
        }
        (RemoveChoice::Keep, false) => format!("Workspace kept at {path}."),
        _ => format!("Workspace change not confirmed by removal receipt: {path}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{app, row};
    use demi_protocol::agent::StopReason;
    use ratatui::{
        Terminal,
        backend::TestBackend,
        buffer::Buffer,
        style::{Color, Modifier},
    };

    fn stopped_creator() -> App {
        let mut app = app();
        let a = &mut app.agents[0];
        a.lifecycle = Lifecycle::Stopped(StopReason::User);
        a.workspace_id = Some("ws-test".into());
        a.workspace_creator = Some(a.id.clone());
        a.jj_workspace = Some("demi-test".into());
        a.cwd = "/path/to/a/managed/workspace".into();
        app
    }

    fn render(app: &mut App, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn painted_at(buffer: &Buffer, part: &str) -> Option<(u16, u16)> {
        (0..buffer.area.height).find_map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            row.find(part).map(|x| (x as u16, y))
        })
    }

    fn press(app: &mut App, code: KeyCode) {
        app.route_remove_dialog(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn implementation_cleanup_distinguishes_an_active_workspace_from_a_failed_plan() {
        let app = stopped_creator();
        let mut worker = app.agents[0].clone();
        worker.parent_id = Some(app.agents[1].id.clone());
        worker.workspace_project_lead = worker.parent_id.clone();
        let choices = |row: &AgentRow| {
            app.remove_plan(row)
                .unwrap()
                .unavailable
                .map(|c| c.is_none())
        };
        // Keep / forget registration / delete. Only combined deletion may
        // reap a managed descendant with a live workspace.
        assert_eq!(choices(&worker), [false, false, true]);
        worker.lifecycle = Lifecycle::Failed {
            message: "add failed".into(),
        };
        worker.jj_workspace = None;
        assert_eq!(choices(&worker), [true, false, true]);
        worker.workspace_creator = worker.parent_id.clone();
        assert_eq!(choices(&worker), [true, false, false]);
    }

    #[test]
    fn delete_sheet_styles_scope_controls_and_irreversible_consequence() {
        for (width, height) in [(40, 22), (54, 28), (40, 40), (80, 24), (120, 24)] {
            let mut app = stopped_creator();
            app.agents[0].cwd = "/tmp/**literal**/[file]".into();
            app.open_remove();
            let review = render(&mut app, width, height);
            let path_label = painted_at(&review, "Agent directory:").unwrap();
            assert_eq!(review[path_label].fg, theme::ACCENT_COLOR);
            assert!(review[path_label].modifier.contains(Modifier::BOLD));
            let path = painted_at(&review, "**literal**").unwrap();
            assert!(!review[path].modifier.contains(Modifier::BOLD));
            let action = painted_at(&review, "D Review file deletion").unwrap();
            assert_eq!(review[action].fg, Color::Red);
            assert!(review[action].modifier.contains(Modifier::BOLD));
            press(&mut app, KeyCode::Char('D'));
            let review = render(&mut app, width, height);
            let danger = painted_at(&review, "Permanently delete").unwrap();
            assert_eq!(review[danger].fg, Color::Reset);
            assert!(review[danger].modifier.contains(Modifier::BOLD));
            let accept = painted_at(&review, "Enter delete files").unwrap();
            assert_eq!(review[accept].fg, Color::Red);
            assert_eq!(accept.1, height - 1);
            assert!(matches!(
                &app.remove.as_ref().unwrap().stage,
                Stage::Review {
                    files: true,
                    visible: true,
                    ..
                }
            ));
            press(&mut app, KeyCode::Esc);
            assert!(
                app.pending.is_none(),
                "Esc at {width}×{height} must not delete"
            );
        }
    }

    #[test]
    fn pending_delete_and_uncertain_receipt_do_not_show_accept_controls() {
        let mut app = stopped_creator();
        app.open_remove();
        render(&mut app, 54, 28);
        press(&mut app, KeyCode::Enter);
        let waiting = render(&mut app, 54, 28);
        let wait = painted_at(&waiting, "Awaiting receipt:").unwrap();
        assert_eq!(waiting[wait].fg, theme::ACCENT_COLOR);
        assert!(painted_at(&waiting, "Enter/k").is_none());
        let Some(Work::Remove { id, choice }) = app.pending.take() else {
            panic!("expected the reviewed deletion");
        };
        app.removed(
            &id,
            choice,
            Err(OperationError::Unconfirmed("[*literal*]".into())),
        );
        let receipt = render(&mut app, 54, 28);
        assert_eq!(receipt[(0, 0)].fg, Color::Red);
        assert!(painted_at(&receipt, "Delete not completed").is_some());
        assert!(painted_at(&receipt, "[*literal*]").is_some());
        assert!(painted_at(&receipt, "Enter/k").is_none());
        assert!(app.pending.is_none());
    }

    #[test]
    fn hidden_delete_has_only_one_issue_for_a_clipped_unconfirmed_receipt() {
        let mut app = stopped_creator();
        app.open_remove();
        render(&mut app, 54, 28);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        let Some(Work::Remove { id, choice }) = app.pending.take() else {
            panic!("expected the reviewed deletion");
        };
        app.removed(
            &id,
            choice,
            Err(OperationError::Unconfirmed("long diagnostic".repeat(10))),
        );
        render(&mut app, 40, 22);
        assert_eq!(app.issue_categories().count(), 1);
    }

    #[test]
    fn clipped_delete_sheet_does_not_publish_a_key_choice() {
        let mut app = stopped_creator();
        app.agents[0].cwd = format!("/tmp/{}", "a/".repeat(400)).into();
        app.open_remove();
        let review = render(&mut app, 40, 22);
        assert!(painted_at(&review, "Resize or Esc to cancel").is_some());
        assert!(painted_at(&review, "Enter/k").is_none());
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none());
    }

    #[test]
    fn stale_descendant_with_full_ids_and_directory_has_both_delete_reviews_on_phone() {
        const AGENT: &str = "01H23456789ABCDEFGHJKMNPQR";
        const WORKSPACE: &str = "01J23456789ABCDEFGHJKMNPQR";
        for lifecycle in [
            Lifecycle::Stopped(StopReason::User),
            Lifecycle::Parked { auto: None },
        ] {
            let mut app = stopped_creator();
            let a = &mut app.agents[0];
            a.lifecycle = lifecycle;
            a.id = AGENT.into();
            a.name = "Review implementation workspace and packaging flow".into();
            a.parent_id = Some("agent-b".into());
            a.workspace_id = Some(WORKSPACE.into());
            a.workspace_creator = Some(a.id.clone());
            a.workspace_project_lead = a.parent_id.clone();
            a.workspace_stale = true;
            a.jj_workspace = Some("demi-review-implementation-workspace".into());
            a.cwd = format!("/home/example/.local/share/demi/workspaces/demi-fc738742/{WORKSPACE}")
                .into();
            app.selected = Some(AGENT.into());
            app.open_remove();
            for files in [false, true] {
                let review = render(&mut app, 40, 22);
                assert!(
                    painted_at(&review, "Resize or Esc to cancel").is_none(),
                    "files={files}: {review:?}"
                );
                for field in [
                    "Agent ID:",
                    "Creator ID:",
                    "Workspace:",
                    "Agent directory:",
                    AGENT,
                    WORKSPACE,
                    "/home/example/",
                ] {
                    assert!(
                        painted_at(&review, field).is_some(),
                        "missing {field}: {review:?}"
                    );
                }
                assert!(
                    matches!(&app.remove.as_ref().unwrap().stage, Stage::Review { files: stage, visible: true, .. } if *stage == files)
                );
                if files {
                    assert!(painted_at(&review, "Permanently delete").is_some());
                    assert!(painted_at(&review, "Enter delete files").is_some());
                    press(&mut app, KeyCode::Enter);
                    assert!(
                        matches!(&app.pending, Some(Work::Remove { id, choice: RemoveChoice::Delete }) if id.0 == AGENT)
                    );
                } else {
                    assert!(painted_at(&review, "Keep / Forget unavailable:").is_some());
                    assert!(painted_at(&review, "D Review file deletion").is_some());
                    press(&mut app, KeyCode::Enter);
                    press(&mut app, KeyCode::Char('f'));
                    assert!(app.pending.is_none());
                    press(&mut app, KeyCode::Char('D'));
                    assert!(app.pending.is_none());
                }
            }
        }
    }

    #[test]
    fn delete_files_needs_a_recent_visible_second_decision() {
        let mut app = stopped_creator();
        app.open_remove();
        render(&mut app, 40, 22);
        press(&mut app, KeyCode::Char('D'));
        assert!(matches!(
            &app.remove.as_ref().unwrap().stage,
            Stage::Review {
                files: true,
                visible: false,
                ..
            }
        ));
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none());
        render(&mut app, 54, 28);
        press(&mut app, KeyCode::Char('D'));
        assert!(app.pending.is_none(), "held D never deletes");
        app.terminal_resized();
        press(&mut app, KeyCode::Enter);
        assert!(
            app.pending.is_none(),
            "resize invalidates the painted decision"
        );
        render(&mut app, 40, 22);
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(&app.pending, Some(Work::Remove { id, choice: RemoveChoice::Delete }) if id.0 == "agent-a")
        );
    }

    #[test]
    fn new_workspace_member_invalidates_even_an_accepted_local_removal() {
        let mut app = stopped_creator();
        app.open_remove();
        render(&mut app, 54, 28);
        press(&mut app, KeyCode::Char('D'));
        render(&mut app, 54, 28);
        press(&mut app, KeyCode::Enter);
        let work = app.pending.take().expect("queued owner operation");
        let mut other = row("later-member");
        other.workspace_id = Some("ws-test".into());
        app.agents.push(other);
        assert!(!app.allow_reviewed_dispatch(&work));
        assert!(matches!(
            &app.remove.as_ref().unwrap().stage,
            Stage::Done { ok: false, .. }
        ));
    }
}
