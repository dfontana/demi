//! Review removal against the exact stopped agent and registered workspace
//! membership. File deletion is a separate decision, never a prefix action.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, Lifecycle, Role};
use demi_protocol::history::{RemoveResult, RemoveWorkspace};
use demi_protocol::ids::{AgentId, WorkspaceId};
use demi_render::{theme, wrap::wrap_line_indent};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::board::safe_inline;
use super::message::{RecoveryOrigin, Severity};
use super::operations::draw_operation_sheet;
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
    fn lines(&self, name: &str, files: bool) -> Vec<String> {
        let mut lines = vec![
            format!("{name} · {}", safe_inline(&lifecycle_name(&self.lifecycle))),
            "Remove the agent record and Demi logs.".into(),
        ];
        if let Some(id) = &self.workspace {
            let creator = self
                .creator
                .as_ref()
                .map_or_else(|| "unknown".into(), |id| safe_inline(&id.0));
            lines.push(format!(
                "Workspace {} · {} other registered users",
                safe_inline(&id.0),
                self.users.len()
            ));
            lines.push(format!("Creator ID: {creator}"));
            if let Some(jj) = &self.jj {
                lines.push(format!(
                    "JJ: {}@{}",
                    safe_inline(jj),
                    if self.stale { " · stale" } else { "" }
                ));
            }
            lines.push(format!(
                "Agent directory: {}",
                safe_inline(&self.cwd.display().to_string())
            ));
        } else {
            lines.push("No Demi workspace (shared checkout). Files stay.".into());
        }
        if files {
            lines.push("Permanently delete eligible Demi-owned workspace files and its disposable cache. The daemon verifies ownership and other users.".into());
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
        let lines = match result {
            Err(OperationError::NotAttempted(error)) => vec![format!(
                "Delete {shown} not attempted: {}",
                safe_inline(&error)
            )],
            Err(OperationError::Refused(error)) => {
                vec![format!("{shown} was not deleted: {}", safe_inline(&error))]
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
        let (title, lines, footer) = match &mut dialog.stage {
            Stage::Review {
                plan,
                files,
                visible,
            } => {
                visible_choice = Some(visible);
                let mut lines = plan.lines(&name, *files);
                let footer = if blocked {
                    "Waiting for current command · Esc"
                } else if *files {
                    "Enter delete files · Esc back"
                } else {
                    for ((key, label), unavailable) in [
                        ("Enter/k", "Keep workspace"),
                        ("f", "Forget workspace; keep files"),
                        ("D", "Review file deletion…"),
                    ]
                    .into_iter()
                    .zip(plan.unavailable)
                    {
                        lines.push(match unavailable {
                            Some(reason) => format!("{label} unavailable: {reason}"),
                            None => format!("{key}  {label}"),
                        });
                    }
                    "Esc cancel"
                };
                (
                    if *files {
                        "Delete files?"
                    } else {
                        "Delete agent?"
                    },
                    lines,
                    footer,
                )
            }
            Stage::Pending(_, _) => (
                "Delete agent",
                vec![format!("Deleting {name} · awaiting receipt")],
                "Esc hide · deletion continues",
            ),
            Stage::Done { ok, lines, scroll } => {
                receipt_scroll = Some(scroll);
                (
                    if *ok {
                        "Delete receipt"
                    } else {
                        "Delete not completed"
                    },
                    lines.clone(),
                    "Esc close · ↑/↓ scroll",
                )
            }
        };
        let body = draw_operation_sheet(frame, area, title.to_owned());
        if body.is_empty() {
            return;
        }
        let content = Rect::new(
            body.x,
            body.y,
            body.width,
            body.height.saturating_sub(u16::from(!footer.is_empty())),
        );
        let lines: Vec<_> = lines
            .into_iter()
            .flat_map(|line| wrap_line_indent(Line::raw(line), area.width.into(), None))
            .collect();
        let fits = lines.len() <= usize::from(content.height)
            && footer.chars().count() <= usize::from(body.width);
        if let Some(visible) = visible_choice {
            *visible = fits && !blocked;
            if !fits {
                let line = demi_render::wrap::truncate(
                    Line::raw("Resize or Esc to cancel"),
                    body.width.into(),
                );
                frame.render_widget(Paragraph::new(line), body);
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
        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), content);
        if !footer.is_empty() {
            frame.render_widget(
                Paragraph::new(Line::styled(footer, theme::MUTED)),
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
            );
        }
    }
}

fn workspace_receipt(choice: RemoveChoice, result: &RemoveResult) -> String {
    let Some(path) = &result.workspace_path else {
        return if result.workspace_id.is_none() {
            "No Demi workspace; shared checkout kept.".into()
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
    use ratatui::{Terminal, backend::TestBackend};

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

    fn render(app: &mut App, width: u16, height: u16) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
    }

    fn press(app: &mut App, code: KeyCode) {
        app.route_remove_dialog(KeyEvent::new(code, KeyModifiers::NONE));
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
