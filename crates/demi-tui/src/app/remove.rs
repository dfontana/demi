//! `space o d`: delete a stopped leaf agent or peer director, with an explicit
//! workspace choice (DESIGN §12). The dialog names the agent and its state,
//! offers only the workspace outcomes the removal rules allow and says why the
//! others are unavailable; demid still enforces every rule and its refusal is shown.

use crossterm::event::{KeyCode as CrosstermKeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, Lifecycle, Role};
use demi_protocol::history::{RemoveResult, RemoveWorkspace};
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use super::message::{RecoveryOrigin, Severity};
use super::tree::lifecycle_name;
use super::{App, NO_AGENT_SELECTED, OperationError, OperationResult};
use crate::worker::Work;

const DIALOG_WIDTH: u16 = 76;

/// What happens to the agent's workspace when it is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoveChoice {
    /// `demi agent remove --keep-workspace`: the jj workspace and directory stay.
    Keep,
    /// Forget under the removal's checks; the directory and cache stay.
    Forget,
    /// `demi agent remove`: forget and delete an eligible Demi-owned directory
    /// and its cache by default.
    Delete,
}

impl RemoveChoice {
    const ALL: [Self; 3] = [Self::Keep, Self::Forget, Self::Delete];

    const fn key(self) -> &'static str {
        match self {
            Self::Keep => "k",
            Self::Forget => "f",
            Self::Delete => "D",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Keep => "delete agent; keep the workspace (enter)",
            Self::Forget => "delete agent; forget the workspace, keep its directory",
            Self::Delete => "delete agent; forget the workspace, delete its directory and cache",
        }
    }

    /// One `agents.remove` call, so a refusal changes nothing.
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
    stage: Stage,
}

impl RemoveDialog {
    pub(super) fn owns_pending(&self, id: &AgentId) -> bool {
        &self.id == id && matches!(self.stage, Stage::Pending(_))
    }
}

enum Stage {
    Confirm {
        state: String,
        workspace: String,
        /// Per choice: `None` when available, else why not.
        unavailable: [Option<String>; 3],
        note: Option<String>,
    },
    Pending(RemoveChoice),
    Done {
        ok: bool,
        lines: Vec<String>,
        /// First wrapped row shown, for results taller than the screen.
        scroll: u16,
    },
}

impl App {
    /// `space o d` on the selected agent: refuse a known primary, live agent or
    /// one with children, else confirm. demid remains authoritative if the
    /// primary identity is unavailable in this snapshot.
    pub(super) fn open_remove(&mut self) {
        let Some(row) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|a| &a.id == id))
            .cloned()
        else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        };
        let name = &row.name;
        if row.role == Role::Director && self.primary_director_id.as_ref() == Some(&row.id) {
            self.notice(
                Severity::Warning,
                format!("Delete {name} refused: this is the primary director; use `demi agent director recreate` to preserve its history"),
            );
            return;
        }
        if matches!(
            row.lifecycle,
            Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Running | Lifecycle::Attached
        ) {
            self.notice(
                Severity::Warning,
                format!(
                    "Delete {name} refused: it is {}; stop it first (space o p parks, space o k kills)",
                    row.lifecycle.as_str()
                ),
            );
            return;
        }
        let children = self.names(|a| a.parent_id.as_ref() == Some(&row.id));
        if !children.is_empty() {
            self.notice(
                Severity::Warning,
                format!(
                    "Delete {name} refused: the agent still has children ({}); delete them first",
                    children.join(", ")
                ),
            );
            return;
        }
        let stage = self.confirm_stage(&row);
        self.remove = Some(RemoveDialog {
            id: row.id.clone(),
            name: row.name.clone(),
            stage,
        });
        self.dirty = true;
    }

    fn names(&self, which: impl Fn(&AgentRow) -> bool) -> Vec<String> {
        let mut names: Vec<_> = self
            .agents
            .iter()
            .filter(|a| which(a))
            .map(|a| a.name.clone())
            .collect();
        names.sort();
        names
    }

    fn confirm_stage(&self, row: &AgentRow) -> Stage {
        let state = lifecycle_name(&row.lifecycle);
        let (workspace, forget, delete) = match (&row.workspace_id, &row.jj_workspace) {
            (None, _) => {
                let why = "shared mode: it has no Demi workspace".to_owned();
                (
                    "none (shared mode)".to_owned(),
                    Some(why.clone()),
                    Some(why),
                )
            }
            (Some(ws), jj) => {
                let others = self.names(|a| a.id != row.id && a.workspace_id.as_ref() == Some(ws));
                let shown = jj
                    .as_ref()
                    .map_or("forgotten or never created".to_owned(), |jj| {
                        format!("{jj}@")
                    });
                if let Some(creator) = row.workspace_creator.as_ref().filter(|id| *id != &row.id) {
                    let why = format!(
                        "joined workspace; only the creator ({creator}) can be used to dispose of it"
                    );
                    (shown, Some(why.clone()), Some(why))
                } else if !others.is_empty() {
                    let why = format!("the workspace is also used by {}", others.join(", "));
                    (shown, Some(why.clone()), Some(why))
                } else if jj.is_none() {
                    // Delete can finish cache cleanup only after a verified
                    // directory deletion; a retained directory is not reclaimed.
                    (
                        shown,
                        Some("the workspace is already forgotten or was never created".into()),
                        None,
                    )
                } else {
                    (shown, None, None)
                }
            }
        };
        let mut unavailable = [None, forget, delete];
        if row.jj_workspace.is_some()
            && row.workspace_creator.as_ref() == Some(&row.id)
            && row
                .workspace_project_lead
                .as_ref()
                .is_some_and(|lead| lead != &row.id)
        {
            let why = "independent descendant; fold its work and delete its workspace when deleting the agent";
            unavailable[0] = Some(why.into());
            unavailable[1] = Some(why.into());
        }
        Stage::Confirm {
            state,
            workspace,
            unavailable,
            note: None,
        }
    }

    /// The dialog owns every key while open. Returns whether it was open.
    pub(super) fn route_remove_dialog(&mut self, key: KeyEvent) -> bool {
        let mutation_pending = self.mutation_pending();
        let Some(dialog) = self.remove.as_mut() else {
            return false;
        };
        self.dirty = true;
        match &mut dialog.stage {
            Stage::Confirm {
                unavailable, note, ..
            } => {
                let cancel = matches!(
                    key.code,
                    CrosstermKeyCode::Esc | CrosstermKeyCode::Char('n' | 'q')
                ) || (key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.code == CrosstermKeyCode::Char('c'));
                if cancel {
                    let name = dialog.name.clone();
                    self.remove = None;
                    self.notice(Severity::Info, format!("Delete {name} cancelled"));
                    return true;
                }
                // D is the existing uppercase directory-delete choice. All
                // other acceptance keys must be unmodified presses.
                let modifiers_ok = key.modifiers.is_empty()
                    || (key.code == CrosstermKeyCode::Char('D')
                        && key.modifiers == KeyModifiers::SHIFT);
                if key.kind != KeyEventKind::Press || !modifiers_ok {
                    return true;
                }
                let choice = match key.code {
                    CrosstermKeyCode::Enter | CrosstermKeyCode::Char('k') => RemoveChoice::Keep,
                    CrosstermKeyCode::Char('f') => RemoveChoice::Forget,
                    CrosstermKeyCode::Char('D') => RemoveChoice::Delete,
                    _ => return true,
                };
                let index = RemoveChoice::ALL.iter().position(|c| *c == choice).unwrap();
                if let Some(why) = &unavailable[index] {
                    *note = Some(format!("{} is unavailable: {why}", choice.key()));
                    return true;
                }
                if mutation_pending {
                    *note = Some("Another action is in progress; try again".into());
                    return true;
                }
                let (id, name) = (dialog.id.clone(), dialog.name.clone());
                dialog.stage = Stage::Pending(choice);
                self.queue_lifecycle(Work::Remove { id, choice }, format!("Deleting {name}…"));
            }
            // The removal carries on; its result reopens the dialog.
            Stage::Pending(_) => {
                if matches!(
                    key.code,
                    CrosstermKeyCode::Esc | CrosstermKeyCode::Char('q')
                ) {
                    self.remove = None;
                }
            }
            // j/k scroll a long result; any other key closes it.
            Stage::Done { scroll, .. } => match key.code {
                CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                    *scroll = scroll.saturating_add(1);
                }
                CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                    *scroll = scroll.saturating_sub(1);
                }
                _ => self.remove = None,
            },
        }
        true
    }

    pub(super) fn removed(
        &mut self,
        id: &AgentId,
        choice: RemoveChoice,
        result: OperationResult<RemoveResult>,
    ) {
        self.clear_mutation_progress();
        let name = match &self.remove {
            Some(d) if &d.id == id => d.name.clone(),
            _ => self.agent_name(id),
        };
        let ok = result.is_ok();
        let lines = match result {
            Err(OperationError::NotAttempted(error)) => {
                vec![format!("Delete {name} not attempted: {error}")]
            }
            Err(OperationError::Refused(error)) => vec![format!("{name} was not deleted: {error}")],
            Err(OperationError::Unconfirmed(error)) => {
                self.recovery(
                    RecoveryOrigin::Mutation("remove", id.clone()),
                    Severity::Error,
                    format!("Delete {name} not confirmed"),
                    format!("Delete {name} was not confirmed: {error}. Inspect its registration and workspace before retrying. Demi did not retry."),
                );
                vec![
                    format!("Delete {name} not confirmed: {error}"),
                    "Inspect its registration and workspace before trying again.".into(),
                ]
            }
            Ok(r) => {
                let mut lines = vec![format!("Deleted {name}.")];
                lines.extend(
                    self.workspace_line(id, choice, &r)
                        .lines()
                        .map(str::to_owned),
                );
                lines
            }
        };
        self.remove = Some(RemoveDialog {
            id: id.clone(),
            name,
            stage: Stage::Done {
                ok,
                lines,
                scroll: 0,
            },
        });
    }

    /// What became of the workspace after agent removal.
    fn workspace_line(&self, id: &AgentId, choice: RemoveChoice, r: &RemoveResult) -> String {
        let Some(path) = &r.workspace_path else {
            return match r.workspace_id {
                None => "It had no Demi workspace (shared mode).".into(),
                Some(_) => "Its workspace was never created; nothing to clean up.".into(),
            };
        };
        let path = path.display();
        match choice {
            RemoveChoice::Delete => {
                return format!("Workspace forgotten; directory and cache deleted ({path}).");
            }
            RemoveChoice::Forget => {
                return format!("Workspace forgotten; directory kept at {path}.");
            }
            RemoveChoice::Keep => {}
        }
        if r.workspace_forgotten {
            return format!("Its workspace was already forgotten; directory left at {path}.");
        }
        // The removed row may not have been pushed away yet.
        let users = self
            .names(|a| &a.id != id && a.workspace_id.is_some() && a.workspace_id == r.workspace_id);
        let jj = r.jj_workspace.as_deref().unwrap_or("demi-<id>");
        if users.is_empty() {
            format!(
                "Workspace kept at {path}.\nTo forget it, run in its repo: jj workspace forget {jj}"
            )
        } else {
            format!(
                "Workspace kept at {path}; still used by {}.",
                users.join(", ")
            )
        }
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

    /// Mouse and paste never reach the panes behind the dialog; a click
    /// closes a finished result.
    pub(super) fn remove_dialog_swallows_pointer(&mut self, click: bool) -> bool {
        match &self.remove {
            None => false,
            Some(RemoveDialog {
                stage: Stage::Done { .. },
                ..
            }) if click => {
                self.remove = None;
                self.dirty = true;
                true
            }
            Some(_) => true,
        }
    }

    pub(super) fn draw_remove(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(dialog) = &mut self.remove else {
            return;
        };
        let width = DIALOG_WIDTH.min(area.width);
        if width < 12 || area.height < 5 {
            return;
        }
        let name = &dialog.name;
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut shown_scroll = None;
        let (title, border) = match &mut dialog.stage {
            Stage::Confirm {
                state,
                workspace,
                unavailable,
                note,
            } => {
                // The choices come right after the question, so a short
                // screen clips the explanation, never a live choice.
                lines.push(Line::from(vec![
                    Span::raw("Delete "),
                    Span::raw(name.clone()).bold(),
                    Span::raw(format!(" ({state})?")),
                ]));
                for (choice, why) in RemoveChoice::ALL.iter().zip(unavailable) {
                    let key = Span::styled(format!(" {} ", choice.key()), theme::ACCENT);
                    match why {
                        None => lines.push(Line::from(vec![key, Span::raw(choice.label())])),
                        Some(why) => lines.push(
                            Line::from(vec![
                                Span::raw(format!(" {} ", choice.key())),
                                Span::raw(format!("{} (unavailable: {why})", choice.label())),
                            ])
                            .style(theme::MUTED),
                        ),
                    }
                }
                if let Some(note) = note {
                    lines.push(Line::styled(format!("Warning: {note}"), theme::ATTENTION));
                }
                lines.push(Line::default());
                lines.push(Line::from(format!("Workspace: {workspace}")));
                lines.push(Line::from(
                    "Deletes the agent's row, requests and launch logs.",
                ));
                (
                    " Delete agent · esc / n cancels ".to_owned(),
                    theme::ATTENTION,
                )
            }
            Stage::Pending(choice) => {
                lines.push(Line::from(format!(
                    "Deleting {name} ({})…",
                    choice.label().trim_end_matches(" (enter)")
                )));
                (" Delete agent ".to_owned(), theme::ACCENT)
            }
            Stage::Done {
                ok,
                lines: result,
                scroll,
            } => {
                shown_scroll = Some(scroll);
                let style = if *ok { theme::OK } else { theme::ERROR };
                for (i, line) in result.iter().enumerate() {
                    lines.push(if i == 0 {
                        Line::styled(line.clone(), style)
                    } else {
                        Line::from(line.clone())
                    });
                }
                (
                    " Delete agent · j/k scroll · any key closes ".to_owned(),
                    style,
                )
            }
        };
        let inner_width = usize::from(width - 2);
        let lines: Vec<_> = lines
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line_indent(line, inner_width, None))
            .collect();
        let height = (lines.len() as u16 + 2).min(area.height);
        let can_scroll = shown_scroll.is_some() && lines.len() + 2 > usize::from(height);
        let scroll = shown_scroll.map_or(0, |scroll| {
            *scroll = (*scroll).min((lines.len() as u16 + 2).saturating_sub(height));
            *scroll
        });
        let modal = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        if can_scroll {
            self.hit_rects.remove_result = modal;
        }
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(lines).scroll((scroll, 0)).block(
                Block::default()
                    .title(title)
                    .borders(Borders::ALL)
                    .border_style(border),
            ),
            modal,
        );
    }
}
