//! One Overview for a registered project, independent of its handler and
//! of how any of its chats are placed on disk.
use super::*;

const COLUMN_GAP: usize = 2;
const MIN_NAME: usize = 7;
const CONTEXT_GAP: &str = " · ";

impl App {
    fn overview_lead(&self, lead: &AgentId) -> Option<(&AgentId, &AgentRow)> {
        let root = self.desk.root.as_ref()?;
        if !self.desk_verified_lead(root, lead) {
            return None;
        }
        Some((root, self.desk_row_agent(lead)?))
    }

    pub(super) fn desk_overview_rows(&self, lead: &AgentId) -> Vec<Row> {
        let Some((root, row)) = self.overview_lead(lead) else {
            return Vec::new();
        };
        let mut rows = vec![self.overview_chat_row(row)];
        rows.extend(self.chat_rows().into_iter().filter_map(|chat| {
            (chat.root == Some(root)
                && chat.row.parent_id.as_ref() == Some(lead)
                && chat.row.role == Role::Worker)
                .then(|| self.overview_chat_row(chat.row))
        }));
        rows.extend(self.desk_requests(root, lead));
        rows.extend(
            self.local_held_checks(lead)
                .map(|(params, status, number)| {
                    Row::new(
                        RowId::HeldRecovery(params.clone(), false),
                        "Check held recovery",
                        number.map_or_else(|| "Read only".into(), |n| format!("Check #{n}")),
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
        if self.project_first_prompt(root, lead).is_some() {
            rows.push(Row::new(
                RowId::FirstPrompt(lead.clone()),
                "First prompt",
                "Local copy",
                "Read only · this TUI",
            ));
        }
        rows.extend(self.desk_topic_rows(lead));
        rows
    }

    fn overview_chat_row(&self, row: &AgentRow) -> Row {
        let needs_owner =
            row.open_requests > 0 || self.inbox.requests.iter().any(|r| r.agent_id == row.id);
        // Show the chat's own state. A nested worker is not an Overview chat
        // row, even if that worker has an actionable branch request here.
        let work = self.desk_work_status(row, BranchWork::Clear, needs_owner);
        let status = if self.authoritative_snapshot_received && !self.telemetry_current() {
            "Status unknown".to_owned()
        } else if work.report_issue() {
            work.label.clone()
        } else {
            let status = super::super::chat_details::session_status(row);
            if status == "idle" {
                "Idle".to_owned()
            } else {
                status
            }
        };
        let visible_status = overview_visible_status(self.desk.pane.width, &status);
        let name_room = usize::from(self.desk.pane.width).saturating_sub(
            "  ".width()
                + visible_status.width()
                + COLUMN_GAP * usize::from(!visible_status.is_empty()),
        );
        let name = self.desk_agent_label(&row.id, name_room);
        let location = super::super::workspace_header_label(row);
        let workspace_inline = location.as_ref().is_some_and(|location| {
            name.width() + CONTEXT_GAP.width() + location.width() <= name_room
        });
        let title = if workspace_inline {
            format!(
                "{name}{CONTEXT_GAP}{}",
                location.as_deref().unwrap_or_default()
            )
        } else {
            name
        };
        let mut context = Vec::new();
        if self.desk_chat_draft_present(&row.id) {
            context.push("Draft held".to_owned());
        }
        if row.held > 0 {
            context.push(format!("{} held", row.held));
        }
        if let Some(cue) = work.exceptional_turn() {
            context.push(cue.to_owned());
        }
        let workspace_stale = self.telemetry_current() && row.workspace_stale;
        if workspace_stale {
            context.push("WS stale".to_owned());
        }
        // Reserve space for local cues first. Keep the tail of a long
        // workspace name visible when it needs the secondary line.
        let used: usize = context
            .iter()
            .map(|cue| cue.width() + CONTEXT_GAP.width())
            .sum();
        let room = usize::from(self.desk.pane.width).saturating_sub(3 + used);
        if let Some(location) = location {
            if !workspace_inline {
                let workspace = location.strip_prefix("ws:").unwrap_or(&location);
                context.push(format!(
                    "ws:{}",
                    compact_tail(workspace, room.saturating_sub(3))
                ));
            }
        } else if row.lightweight_name_revision.is_some() {
            context.push("No workspace".to_owned());
        } else if !row.cwd.as_os_str().is_empty() {
            context.push(compact_tail(&row.cwd.to_string_lossy(), room.min(25)));
        }
        if self.project_history_incomplete(&row.id) {
            context.push("History incomplete".to_owned());
        }
        if !workspace_stale && let Some(cue) = &work.workspace_cue {
            context.push(cue.clone());
        }
        if let Some(last) = &row.last_activity {
            let preview = preview_line(&last.summary);
            if !preview.is_empty() {
                context.push(preview);
            }
        }
        Row::new(
            RowId::Chat(row.id.clone()),
            title,
            status,
            context.join(CONTEXT_GAP),
        )
        .with_badge_style(if needs_owner || work.emphasis() {
            surface::CONSEQUENCE
        } else {
            theme::MUTED
        })
    }

    pub(super) fn draw_overview_notes(
        &mut self,
        frame: &mut Frame<'_>,
        area: &mut Rect,
        lead: &AgentId,
    ) {
        if area.height <= 4 {
            return;
        }
        let Some((_, row)) = self.overview_lead(lead) else {
            self.desk_line(
                frame,
                take_rows(area, 1),
                "Project no longer registered",
                "",
                false,
                None,
            );
            return;
        };
        if let Some(repository) = row.project_repository.as_deref() {
            let at = take_rows(area, 1);
            let label = "Repository · ";
            let path = compact_tail(
                repository,
                usize::from(at.width).saturating_sub(label.width()),
            );
            draw_desk_note(
                frame,
                at,
                Line::from(vec![
                    Span::styled(label, theme::ACCENT),
                    surface::literal(&path, theme::OWNER),
                ]),
            );
        }
        if let Some(status) = self.overview_discussion_status(lead) {
            self.desk_line(frame, take_rows(area, 1), status, "", false, None);
        }
    }
}

pub(super) fn overview_visible_status(width: u16, status: &str) -> &str {
    let room = usize::from(width).saturating_sub("  ".width());
    if status.width() <= usize::from(width) / 2 && room >= status.width() + COLUMN_GAP + MIN_NAME {
        status
    } else {
        ""
    }
}
