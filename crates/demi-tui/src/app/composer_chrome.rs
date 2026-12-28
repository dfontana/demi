//! The composer top edge is the only live work indicator. It is neither a
//! progress meter nor a receipt for local UI work.

use super::board::safe_inline;
use super::chat_details::{confirms_work, session_status};
use super::chat_identity::shorten_name;
use super::feedback_layout::PaneFeedback;
use super::message::RecoveryOrigin;
use super::{App, Focus, InputOwner, MCP_STATUS_KEY, plain_text};
use demi_protocol::agent::AgentRow;
use demi_protocol::authority::ProjectHandler;
use demi_protocol::ids::AgentId;
use demi_render::{theme, wrap};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

pub(super) const ECHO_INTERVAL: Duration = Duration::from_millis(50);
const ECHO_WIDTH: usize = 7;
const ECHO_FRAMES: [&str; 16] = [
    "··●●●··",
    "·•●●●•·",
    "·•●●●•·",
    "•●●•●●•",
    "•●●•●●•",
    "●●●·●●●",
    "●●•·•●●",
    "●●•·•●●",
    "●•···•●",
    "●•···•●",
    "●·····●",
    "•·····•",
    "•··•··•",
    "···•···",
    "··•●•··",
    "··•●•··",
];

#[derive(Default)]
pub(super) struct WorkEcho {
    epoch: Option<(AgentId, Instant)>,
    frame: usize,
}

impl WorkEcho {
    pub(super) fn started(&self) -> bool {
        self.epoch.is_some()
    }

    pub(super) fn start(&mut self, recipient: &AgentId, now: Instant) {
        self.epoch.get_or_insert_with(|| (recipient.clone(), now));
    }

    pub(super) fn tick(&mut self, now: Instant, active: Option<&AgentId>, painted: bool) -> bool {
        let previous = self.frame;
        if self
            .epoch
            .as_ref()
            .is_some_and(|(id, _)| Some(id) != active)
        {
            self.epoch = None;
        }
        if let Some(recipient) = active.filter(|_| painted) {
            self.start(recipient, now);
        }
        self.frame = if let Some((_, start)) = &self.epoch {
            // Share one epoch across polls and widths. A slow draw skips to
            // the current frame instead of delaying the cycle or replaying it.
            let steps = now.duration_since(*start).as_nanos() / ECHO_INTERVAL.as_nanos();
            (steps % ECHO_FRAMES.len() as u128) as usize
        } else {
            0
        };
        painted && ECHO_FRAMES[self.frame] != ECHO_FRAMES[previous]
    }

    pub(super) fn until_step(&self, now: Instant) -> Option<Duration> {
        let (_, start) = self.epoch.as_ref()?;
        let elapsed = now.duration_since(*start);
        let offset = elapsed.as_nanos() % ECHO_INTERVAL.as_nanos();
        Some(ECHO_INTERVAL - Duration::from_nanos(offset as u64))
    }

    fn glyphs(&self, cells: usize) -> String {
        ECHO_FRAMES[self.frame]
            .chars()
            .skip((ECHO_WIDTH - cells) / 2)
            .take(cells)
            .collect()
    }
}

#[derive(Default)]
pub(super) struct ComposerChrome {
    pub recipient: Option<AgentId>,
    pub echo_cells: usize,
}

impl App {
    fn send_needs_check(&self, agent: &AgentId) -> bool {
        self.issue_categories().any(|(origin, check)| {
            check && matches!(origin, RecoveryOrigin::Send(target) if target == agent)
        })
    }

    pub(super) fn confirmed_composer_activity(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        if !self.telemetry_current()
            || self.send_needs_check(selected)
            || self.current_topic_send_unconfirmed().is_some()
        {
            return None;
        }
        let activity = self.activity_scope(selected)?;
        let count = activity
            .working()
            .filter(|row| row.id != activity.root.id)
            .count();
        (count > 0 || confirms_work(activity.root)).then_some(count)
    }

    fn activity_label(&self, agent: &AgentRow, width: usize) -> Line<'static> {
        let label = |row: &AgentRow, room| self.agent_label(&row.id, room);
        let current = self.telemetry_current();
        let activity = current.then(|| self.activity_scope(&agent.id)).flatten();
        if !current {
            let state = if !self.link.connected && self.link.problem.is_some() {
                "Offline"
            } else {
                "Unconfirmed"
            };
            let recipient = label(agent, width.saturating_sub(state.width() + 6));
            return Line::styled(format!("{state} · To {recipient}"), theme::ATTENTION);
        }

        let workers: Vec<_> = activity
            .as_ref()
            .into_iter()
            .flat_map(|scope| scope.working())
            .filter(|row| row.id != agent.id)
            .collect();
        if workers.is_empty() {
            return Line::default();
        }

        let count = workers.len();
        if confirms_work(agent) {
            let noun = if agent.role == demi_protocol::agent::Role::Director {
                if count == 1 { "worker" } else { "workers" }
            } else if count == 1 {
                "other"
            } else {
                "others"
            };
            return Line::styled(format!("{count} {noun}"), theme::RUNNING);
        }

        let more = if count > 1 {
            format!(" +{}", count - 1)
        } else {
            String::new()
        };
        let room = width.saturating_sub(more.width());
        if room >= 6 {
            let verb = session_status(workers[0]);
            let name_room = room.saturating_sub(verb.width() + 1);
            let name = label(workers[0], name_room);
            if !name.is_empty() {
                let state = if name.width() + verb.width() < room {
                    format!(" {verb}")
                } else {
                    String::new()
                };
                return Line::styled(format!("{name}{state}{more}"), theme::RUNNING);
            }
        }
        Line::styled(format!("{count} working"), theme::RUNNING)
    }

    pub(super) fn draw_composer_rule(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        agent: &AgentRow,
        feedback: &PaneFeedback,
        completion: Option<Line<'static>>,
        border: Style,
    ) {
        if area.is_empty() || area.height < 2 {
            return;
        }
        let width = usize::from(area.width);
        let stashed = self.has_current_stash() && !self.tty.drops.hovering();
        let stash = if stashed && width >= 32 {
            " ● Stashed "
        } else if stashed && width >= 10 {
            " ● "
        } else {
            ""
        };
        let room = width.saturating_sub(stash.width());
        let needs_check = self.send_needs_check(&agent.id);
        let attachment = self.import_label(agent, room.saturating_sub(2));
        let activity = self.confirmed_composer_activity();
        // A local progress label isn't evidence of work, but it also doesn't
        // erase fresh work evidence. Leave it whole; only spare rule cells move.
        let working = completion.is_none() && activity.is_some();
        let ink_reserve = usize::from(working && room >= 20) * 4;
        let message = if let Some(label) = attachment {
            label
        } else if needs_check && feedback.input.is_none() {
            let room = room.saturating_sub("Check: send to ".width() + 2);
            Line::styled(
                format!(
                    "Check: send to {}",
                    self.chat_header.tags.label(agent, &self.agents, room)
                ),
                theme::ATTENTION,
            )
        } else if let Some(label) = feedback.input.clone().or(completion) {
            label
        } else {
            let room = room.saturating_sub(2 + ink_reserve);
            if let Some(topic) = self.active_topic() {
                // The recipient and its idle state are already in the header.
                // Keep the subject intact before adding optional live detail.
                let prefix = if self.telemetry_current() {
                    "Topic · "
                } else if self.link.connected {
                    "Unconfirmed · Topic · "
                } else {
                    "Offline · Topic · "
                };
                let title = shorten_name(
                    &safe_inline(&topic.subject),
                    room.saturating_sub(prefix.width()),
                );
                let mut spans = vec![
                    Span::styled(prefix, theme::MUTED),
                    Span::styled(title, theme::OWNER),
                ];
                if let Some(count) = activity.filter(|count| *count > 0) {
                    let workers = format!(" · {count} working");
                    if spans.iter().map(Span::width).sum::<usize>() + workers.width() <= room {
                        spans.push(Span::styled(workers, theme::RUNNING));
                    }
                }
                Line::from(spans)
            } else {
                self.activity_label(agent, room)
            }
        };
        let labels = wrap::truncate(message, room.saturating_sub(2));
        let length = labels.width();
        let trace = if length == 0 { 0 } else { length + 2 };
        let blank = room.saturating_sub(trace);
        self.composer_chrome.recipient = Some(agent.id.clone());
        let mut spans = Vec::new();
        if trace > 0 {
            spans.push(Span::styled(" ", border));
            spans.extend(labels.spans);
            spans.push(Span::styled(" ", border));
        }
        // Use the first spare cells after the label. Keep the center of the
        // symmetric design at narrow widths; never move through the rule.
        let echo_cells = if working && !self.reduce_motion {
            match blank {
                0..=3 => 0,
                4 => 3,
                5..=6 => 5,
                _ => ECHO_WIDTH,
            }
        } else {
            0
        };
        self.composer_chrome.echo_cells = echo_cells;
        if echo_cells > 0 {
            let style = if border == theme::OK {
                theme::WORK_ECHO_INSERT
            } else {
                theme::WORK_ECHO
            };
            spans.push(Span::styled(self.work_echo.glyphs(echo_cells), style));
        }
        spans.push(Span::styled("─".repeat(blank - echo_cells), border));
        spans.push(Span::styled(stash, theme::ACCENT));
        frame
            .buffer_mut()
            .set_line(area.x, area.y, &Line::from(spans), area.width);
    }

    pub(super) fn draw_shell_footer(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let width = usize::from(area.width);
        let owner = self.input_owner();
        let mode = if self.focus == Focus::Input && owner == InputOwner::Pane {
            super::editor::composer_mode(&self.editor)
        } else {
            Line::default()
        };
        let mut left = mode.spans;
        let current = self.telemetry_current();
        // An outstanding terminal transfer consumes Enter and Esc before
        // project actions. Keep the audience visible, not a false Send hint.
        let cancel = if (owner == InputOwner::Pane
            && self.focus == Focus::Input
            && self.editor.is_inserting())
            || self.painted_project_input().is_some()
        {
            if self.import_pending() {
                Some("Esc cancel copy")
            } else if self.paste_pending() {
                Some("Esc cancel paste")
            } else {
                None
            }
        } else {
            None
        };
        if owner == InputOwner::Pane
            && current
            && self.direct.live_supported
            && self.topic_id().is_none()
            && !area.is_empty()
            && let Some(id) = self.selected.clone()
            && let Some(authority) = self.direct_ready_authority(&id)
        {
            let shared = (authority.handler == ProjectHandler::Director)
                .then_some("Shared reply + prompt excerpt");
            let used = left.iter().map(Span::width).sum::<usize>();
            if cancel.is_some()
                && shared.is_some_and(|s| used + s.width() + "    Esc cancel".width() > width)
            {
                // At 40 columns keep both the sharing disclosure and the
                // escape route; the ordinary mode badge can wait.
                left.clear();
            }
            let used = left.iter().map(Span::width).sum::<usize>();
            let gap = usize::from(used != 0) * 2;
            if self.chat_header.authority_painted(&id)
                && !self.hit_rects.input_rect.is_empty()
                && shared.is_none_or(|text| used + gap + text.width() <= width)
            {
                if let Some(shared) = shared {
                    left.push(Span::raw(" ".repeat(gap)));
                    left.push(Span::styled(shared, theme::ATTENTION));
                }
                self.direct_paint_composer(&id);
            } else {
                self.direct.send_paint_clipped = Some(id);
            }
        }
        if let Some(hint) = cancel {
            let used = left.iter().map(Span::width).sum::<usize>();
            let gap = if used == 0 {
                ""
            } else if used + 2 + hint.width() <= width {
                "  "
            } else {
                " "
            };
            let hint = if used + gap.len() + hint.width() <= width {
                hint
            } else {
                "Esc cancel"
            };
            left.push(Span::raw(gap));
            left.push(Span::styled(hint, theme::MUTED));
        }
        if owner == InputOwner::Pane
            && self.focus != Focus::Inbox
            && !self.chat_header.inbox_painted()
            && !self.inbox.requests.is_empty()
        {
            if !left.is_empty() {
                left.push(Span::raw("  "));
            }
            left.push(Span::styled(
                format!("◆ Inbox {}", self.inbox.requests.len()),
                theme::FOOTER_BADGE,
            ));
        }
        let project_draft = self.project_prompt_root().is_some();
        let (right, clickable) = if project_draft {
            self.project_mcp_footer().unwrap_or_default()
        } else {
            let status = matches!(owner, InputOwner::Pane | InputOwner::Panel)
                .then(|| self.selected_telemetry())
                .flatten()
                .filter(|row| self.conversation_row_current(&row.id))
                .and_then(|row| row.extension_status.get(MCP_STATUS_KEY))
                .map(|raw| safe_inline(&plain_text(raw)))
                .unwrap_or_default();
            (status, false)
        };
        let direct = (owner == InputOwner::Pane && current && cancel.is_none())
            .then(|| self.direct_footer_hints(width))
            .flatten();
        let hints: &[&str] = if self.chat_header.detail.is_some() {
            &["Esc back"]
        } else if self.panels.active() {
            &["Esc panel close"]
        } else if owner != InputOwner::Pane || direct.is_some() || cancel.is_some() {
            &[]
        } else if !current && self.link.problem.is_some() {
            if self.issue_categories().next().is_some() {
                &["Offline · draft kept", "Space l Check"]
            } else if self.global_shortcuts_available() {
                &["Offline · draft kept", "? keys"]
            } else {
                &["Offline · draft kept"]
            }
        } else if !current && self.focus == Focus::Input && self.editor.is_inserting() {
            &["Refreshing · draft kept", "Esc normal"]
        } else if self.focus == Focus::Input && self.editor.is_inserting() {
            &["Enter send", "Esc normal"]
        } else if self.global_shortcuts_available() {
            &["? keys"]
        } else {
            &[]
        };
        for (hint, style) in direct
            .into_iter()
            .flatten()
            .chain(hints.iter().map(|hint| (*hint, theme::MUTED)))
        {
            let used = left.iter().map(Span::width).sum::<usize>();
            let gap = usize::from(used != 0) * 2;
            if used + gap + hint.width() <= width {
                left.push(Span::raw(" ".repeat(gap)));
                left.push(Span::styled(hint, style));
            }
        }
        let used = left.iter().map(Span::width).sum::<usize>();
        if !right.is_empty()
            && used + right.width() + 2 <= width
            && (project_draft || width >= 40 || right.width() <= width / 3)
        {
            let right_width = right.width();
            if clickable {
                self.paint_project_mcp_footer_hit(Rect::new(
                    area.right() - right_width as u16,
                    area.y,
                    right_width as u16,
                    1,
                ));
            }
            left.extend([
                Span::raw(" ".repeat(width - used - right_width)),
                Span::styled(
                    right,
                    if clickable {
                        theme::FOOTER_BADGE
                    } else {
                        theme::MUTED
                    },
                ),
            ]);
        }
        frame.render_widget(
            Paragraph::new(wrap::truncate(Line::from(left), width)),
            area,
        );
    }

    fn direct_footer_hints(&self, width: usize) -> Option<Vec<(&'static str, Style)>> {
        if !matches!(self.focus, Focus::Transcript | Focus::Input) || self.topic_id().is_some() {
            return None;
        }
        let id = self.selected.as_ref()?;
        let blocked = self.direct_composer_hint().is_some();
        let ready = self.direct_ready_authority(id);
        let transcript = self.focus == Focus::Transcript;
        let global = self.global_shortcuts_available();
        let request_opens = transcript
            && self.transcript.view.focused.is_none()
            && ready.as_ref().is_some_and(|a| {
                if a.handler == ProjectHandler::Owner {
                    // With ready owner authority, a pending branch request is the
                    // only send block. This includes requests by other members.
                    blocked
                } else {
                    self.inbox.requests.iter().any(|r| &r.agent_id == id)
                }
            });
        let mut hints = Vec::new();
        if !transcript
            && !blocked
            && self.editor.is_inserting()
            && let Some(hint) = self.attachment_footer_hint(id)
        {
            return Some(vec![(hint, theme::ATTENTION)]);
        }
        if !blocked && self.direct.send_paint_clipped.as_ref() == Some(id) {
            hints.push(("Enlarge to send", theme::ATTENTION));
        }
        if request_opens {
            hints.push((
                if width <= 54 {
                    "Enter request"
                } else {
                    "Enter open request"
                },
                theme::ATTENTION,
            ));
        }
        let exact_scope = global
            && ready
                .as_ref()
                .is_some_and(|a| self.header_handler_target(id).as_ref() == Some(&a.lead_id));
        match ready.map(|a| a.handler) {
            Some(ProjectHandler::Director) => {
                if !self.direct.live_supported {
                    hints.push(("Send unavailable", theme::ATTENTION));
                } else if blocked && !request_opens {
                    hints.push(("Request pending · use Inbox", theme::ATTENTION));
                } else if !blocked
                    && self.focus == Focus::Input
                    && self.editor.is_inserting()
                    && self.direct_send_admission(id).is_ok()
                {
                    hints.push(("Enter send", theme::MUTED));
                }
                if exact_scope && self.toggle_supported(ProjectHandler::Director) {
                    hints.push(("Space p h Take over", theme::MUTED));
                }
            }
            Some(ProjectHandler::Owner) => {
                if blocked && !request_opens {
                    hints.push(("Request pending · use Inbox", theme::ATTENTION));
                } else if self.direct.live_supported
                    && !blocked
                    && self.focus == Focus::Input
                    && self.editor.is_inserting()
                    && self.direct_send_admission(id).is_ok()
                {
                    hints.push(("Enter send", theme::MUTED));
                }
                if exact_scope && self.toggle_supported(ProjectHandler::Owner) {
                    hints.push(("Space p h Hand back", theme::MUTED));
                }
            }
            None if blocked => hints.push(("Check project authority", theme::ATTENTION)),
            None => return None,
        }
        if hints.is_empty() {
            return None;
        }
        if global {
            hints.push(("? keys", theme::MUTED));
        } else if self.focus == Focus::Input && self.editor.is_inserting() {
            hints.push(("Esc normal", theme::MUTED));
        }
        Some(hints)
    }
}
