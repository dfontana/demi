//! The header navigates real agent chats. It never creates a lane or changes
//! the recipient independently of the existing selected-agent state.

use super::{App, Focus, board::safe_inline, centered_rect, mouse::wheel_delta, scroll_into_view};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEventKind};
use demi_protocol::agent::{AgentRow, Lifecycle, Role, RunStatus};
use demi_protocol::ids::AgentId;
use demi_render::{theme, wrap};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use std::path::{Component, Path};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::chat_details::ChatDetail;
use super::chat_identity::{AgentTags, shorten_name};

#[derive(Clone, Copy)]
enum Badge {
    Inbox,
    Updates,
    Handler,
}

type HeaderBadge = (Option<Badge>, String, Style);

fn header_badge_gap(badge: Option<Badge>, label: &str) -> usize {
    if matches!(badge, Some(Badge::Updates)) && label.starts_with(' ') {
        1
    } else {
        2
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Root,
    Project,
}

pub(super) fn location_line(
    workspace: Option<&str>,
    cwd: &Path,
    home: Option<&Path>,
    width: usize,
) -> Line<'static> {
    let mut label = workspace.map_or_else(String::new, safe_inline);
    let cwd = match home
        .filter(|home| home.is_absolute())
        .and_then(|home| cwd.strip_prefix(home).ok())
        .filter(|relative| !relative.components().any(|c| c == Component::ParentDir))
    {
        Some(relative) if relative.as_os_str().is_empty() => "~".into(),
        Some(relative) => format!("~/{}", relative.display()),
        None => cwd.display().to_string(),
    };
    let cwd = safe_inline(&cwd);
    let separator = if label.is_empty() { "" } else { " · " };
    let room = width.saturating_sub(label.width() + separator.width());
    if !cwd.is_empty() && room > 0 {
        label.push_str(separator);
        if cwd.width() <= room {
            label.push_str(&cwd);
        } else {
            let mut used = 1; // leading ellipsis
            let mut offset = cwd.len();
            for (start, grapheme) in cwd.grapheme_indices(true).rev() {
                used += grapheme.width();
                if used > room {
                    break;
                }
                offset = start;
            }
            label.push('…');
            label.push_str(&cwd[offset..]);
        }
    }
    wrap::truncate(Line::from(label), width)
}

// Preserve the former Agents tree palette: live rows style the run state;
// non-live rows dim the name independently of the lifecycle's status color.
pub(super) fn project_status_style(agent: &AgentRow) -> Style {
    match &agent.lifecycle {
        Lifecycle::Running | Lifecycle::Starting => match agent.status {
            RunStatus::Idle => theme::MUTED,
            RunStatus::Error => theme::ERROR,
            RunStatus::WaitingInput | RunStatus::RateLimited | RunStatus::Retrying => {
                theme::ATTENTION
            }
            _ => theme::RUNNING,
        },
        Lifecycle::Failed { .. } => theme::FAILURE,
        Lifecycle::Interrupted { .. } | Lifecycle::Stopped(_) => theme::ATTENTION,
        Lifecycle::Parked { .. } | Lifecycle::Exited => theme::MUTED,
        _ => theme::LIFECYCLE,
    }
}

fn header_state(agent: &AgentRow, current: bool, width: usize) -> String {
    if !current {
        "stale".into()
    } else if width <= 44
        && agent.status == RunStatus::WaitingInput
        && agent.lifecycle == Lifecycle::Running
    {
        "waiting".into()
    } else {
        super::chat_details::session_status(agent)
    }
}

/// Keep the recipient's state and stale-workspace warning together. If even
/// the short warning would displace the state, use one more header row.
fn usage_lines(
    agent: &AgentRow,
    current: bool,
    width: usize,
) -> (Line<'static>, Option<Line<'static>>) {
    let usage = current.then_some(agent.usage.as_ref()).flatten();
    let mut metrics = Line::from(vec![
        Span::styled(super::chat_details::context_summary(usage), theme::MUTED),
        Span::raw("  "),
        Span::styled(super::chat_details::usd(usage), theme::ACCENT),
    ]);
    let style = if current {
        project_status_style(agent)
    } else {
        theme::ATTENTION
    };
    let state = Span::styled(header_state(agent, current, width), style);
    let diff = agent
        .diffstat
        .filter(|_| current && agent.role != Role::Director)
        .map(|diff| format!(" · {} files +{} -{}", diff.files, diff.added, diff.removed));
    let inline = metrics.width() + 3 + state.width();
    let warning = if agent.workspace_stale {
        " · ws stale".width()
    } else {
        0
    };
    let split = inline + warning > width;
    let mut extra = split.then(Line::default);
    let line = extra.as_mut().unwrap_or(&mut metrics);
    if !split {
        line.push_span(Span::styled(" · ", theme::MUTED));
    }
    line.push_span(state);
    if agent.workspace_stale {
        let diff_width = diff.as_ref().map_or(0, |label| label.width());
        let stale = if line.width() + " · workspace stale".width() + diff_width <= width {
            "workspace stale"
        } else {
            "ws stale"
        };
        line.push_span(Span::styled(" · ", theme::MUTED));
        line.push_span(Span::styled(stale, theme::ATTENTION));
    }
    if let Some(label) = diff
        && line.width() + label.width() <= width
    {
        line.push_span(Span::styled(label, theme::MUTED));
    }
    (metrics, extra)
}

const PROJECT_PILL: Style = Style::new()
    .fg(Color::Rgb(40, 105, 131)) // Rosé Pine Dawn pine
    .bg(Color::Rgb(250, 244, 237)) // Dawn base, shown as text under reverse video
    .add_modifier(Modifier::BOLD.union(Modifier::REVERSED));
const UPDATES_PILL: Style = PROJECT_PILL.fg(Color::Rgb(144, 122, 169)); // Dawn iris

impl Control {
    fn index(self) -> usize {
        match self {
            Self::Root => 0,
            Self::Project => 1,
        }
    }
}

#[derive(Default)]
pub(super) struct ChatHeader {
    layout: Option<Rect>,
    buttons: [Rect; 2],
    badges: [Rect; 3],
    painted_handler: Option<AgentId>,
    identity: Rect,
    usage: Rect,
    workspace: Rect,
    painted_recipient: Option<AgentId>,
    painted_root: Option<AgentId>,
    picker: Option<Picker>,
    pub(super) tags: AgentTags,
    pub(super) detail: Option<ChatDetail>,
}

struct Picker {
    origin: Option<AgentId>,
    // Snapshot by ID so arrivals cannot move the choice under the cursor.
    entries: Vec<AgentId>,
    index: usize,
    scroll: usize,
    area: Rect,
    rows: Rect,
}

impl Picker {
    // Like slash completion, each wheel report moves one choice, even when
    // the list fits. Pan by the same step when there is more content to show.
    fn wheel_step(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let step = delta.signum();
        let previous = self.index;
        self.step(step);
        if self.index != previous {
            let max_scroll = self
                .entries
                .len()
                .saturating_sub(usize::from(self.rows.height));
            self.scroll = self.scroll.saturating_add_signed(step).min(max_scroll);
        }
    }

    fn step(&mut self, offset: isize) {
        self.index = self
            .index
            .saturating_add_signed(offset)
            .min(self.entries.len().saturating_sub(1));
    }
}

impl ChatHeader {
    pub(super) fn is_open(&self) -> bool {
        self.picker.is_some() || self.detail.is_some()
    }

    pub(super) fn height(&self) -> Option<u16> {
        self.layout.map(|area| area.height)
    }

    pub(super) fn clear_buttons(&mut self) {
        self.buttons = [Rect::default(); 2];
        self.badges = [Rect::default(); 3];
        self.painted_handler = None;
        self.identity = Rect::default();
        self.usage = Rect::default();
        self.workspace = Rect::default();
        self.painted_recipient = None;
        self.painted_root = None;
        self.layout = None;
    }

    pub(super) fn inbox_painted(&self) -> bool {
        !self.badges[Badge::Inbox as usize].is_empty()
    }

    pub(super) fn authority_painted(&self, id: &AgentId) -> bool {
        self.painted_recipient.as_ref() == Some(id)
            && !self.identity.is_empty()
            && !self.badges[Badge::Handler as usize].is_empty()
    }

    pub(super) fn clear_picker_hits(&mut self) {
        if let Some(detail) = &mut self.detail {
            detail.clear_hits();
        }
        if let Some(picker) = &mut self.picker {
            picker.area = Rect::default();
            picker.rows = Rect::default();
        }
    }
}

impl App {
    pub(super) fn has_directors_control(&self) -> bool {
        self.has_projects_control()
            && self.chat_header.layout.is_none_or(|area| area.width >= 2)
            && self
                .agents
                .iter()
                .any(|row| row.role == Role::Director && row.parent_id.is_none())
    }

    pub(super) fn has_projects_control(&self) -> bool {
        self.chat_header.layout.is_none_or(|area| {
            area.width > 0 && (area.height >= 2 || (area.height == 1 && self.desk_is_open()))
        }) && self
            .selected
            .as_ref()
            .is_some_and(|id| self.agents.iter().any(|row| &row.id == id))
    }

    /// The direct child containing `agent` in this tree. Deep workers still
    /// have their own recipient; this is only the project label/selection.
    fn project_child(&self, root: &AgentId, agent: &AgentId) -> Option<&AgentRow> {
        let mut id = agent;
        for _ in &self.agents {
            let row = self.agents.iter().find(|row| &row.id == id)?;
            id = row.parent_id.as_ref()?;
            if id == root {
                return Some(row);
            }
        }
        None
    }

    fn chat_root(&self) -> Option<AgentId> {
        self.director_root_for(self.selected.as_ref()?)
    }

    pub(super) fn chat_header_key(&mut self, key: KeyEvent) {
        if !key.modifiers.is_empty() {
            return;
        }
        match key.code {
            KeyCode::Enter => match self.focus {
                Focus::Directors => self.open_director_picker(),
                Focus::Projects => self.open_project_desk(),
                _ => {}
            },
            KeyCode::Esc => self.focus = Focus::Transcript,
            _ => return,
        }
        self.dirty = true;
    }

    pub(super) fn open_director_picker(&mut self) {
        if self.panels.active()
            || self.leader.is_some()
            || self.popup.pending_picker.is_some()
            || self.popup.deferred_slash.is_some()
        {
            return;
        }
        let root = self.chat_root();
        let entries: Vec<_> = self
            .director_roots()
            .into_iter()
            .map(|row| row.id.clone())
            .collect();
        let index = entries
            .iter()
            .position(|id| Some(id) == root.as_ref())
            .unwrap_or(0);
        self.transcript_drag = None;
        self.chat_header.picker = Some(Picker {
            origin: self.selected.clone(),
            entries,
            index,
            scroll: 0,
            area: Rect::default(),
            rows: Rect::default(),
        });
        self.dirty = true;
    }

    fn picker_agent(&self, id: &AgentId) -> Option<&AgentRow> {
        self.agents
            .iter()
            .find(|row| &row.id == id)
            .filter(|_| self.director_root_for(id).as_ref() == Some(id))
    }

    fn leave_chat_picker(&mut self, picker: &Picker) {
        // A push could have removed or replaced the old recipient while the
        // picker owned the keys. Don't drop straight into a different draft.
        if self.focus == Focus::Input && self.selected != picker.origin {
            self.focus = Focus::Transcript;
        }
        self.dirty = true;
    }

    pub(super) fn cancel_chat_picker(&mut self) {
        if let Some(picker) = self.chat_header.picker.take() {
            self.leave_chat_picker(&picker);
        }
    }

    fn choose_chat(&mut self) {
        let Some(picker) = self.chat_header.picker.take() else {
            return;
        };
        let Some(id) = picker.entries.get(picker.index) else {
            return;
        };
        if self.picker_agent(id).is_none() {
            self.leave_chat_picker(&picker);
            self.notice(
                super::message::Severity::Warning,
                "Director is no longer available",
            );
        } else {
            // Choosing a director opens General, even when the Desk is open
            // over that same director's chat.
            self.dismiss_project_desk();
            self.selected = Some(id.clone());
            self.focus = Focus::Transcript;
            self.project_layout_only();
            self.sync_editor_agent();
        }
        self.dirty = true;
    }

    pub(super) fn route_chat_picker_key(&mut self, key: KeyEvent) -> bool {
        if self.route_chat_detail_key(key) {
            return true;
        }
        let Some(picker) = &mut self.chat_header.picker else {
            return false;
        };
        if key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('n') if key.kind == crossterm::event::KeyEventKind::Press => {
                    self.cancel_chat_picker();
                    self.open_director_create();
                }
                KeyCode::Esc => self.cancel_chat_picker(),
                KeyCode::Up | KeyCode::Char('k') => picker.step(-1),
                KeyCode::Down | KeyCode::Char('j') => picker.step(1),
                KeyCode::Enter => self.choose_chat(),
                _ => {}
            }
        }
        self.dirty = true;
        true
    }

    pub(super) fn chat_header_mouse(&mut self, kind: MouseEventKind, at: Position) -> bool {
        if self.chat_detail_mouse(kind, at) {
            return true;
        }
        if let Some(picker) = &mut self.chat_header.picker {
            match kind {
                MouseEventKind::Down(MouseButton::Left) if picker.rows.contains(at) => {
                    let index = picker.scroll + usize::from(at.y - picker.rows.y);
                    if picker.entries.get(index).is_some() {
                        picker.index = index;
                        self.choose_chat();
                    }
                }
                MouseEventKind::Down(MouseButton::Left)
                    if !picker.area.is_empty() && !picker.area.contains(at) =>
                {
                    self.cancel_chat_picker();
                }
                _ => {
                    if let Some(delta) = wheel_delta(kind).filter(|_| picker.area.contains(at)) {
                        picker.wheel_step(delta);
                        self.dirty = true;
                    }
                }
            }
            return true;
        }
        if kind != MouseEventKind::Down(MouseButton::Left)
            || matches!(self.focus, Focus::Inbox | Focus::Board | Focus::Artifacts)
            || self.chat_header.painted_recipient != self.selected
            || self.chat_header.painted_root != self.chat_root()
        {
            return false;
        }
        if self.chat_header.badges[Badge::Inbox as usize].contains(at) {
            self.open_inbox();
            self.dirty = true;
        } else if self.chat_header.badges[Badge::Updates as usize].contains(at) {
            self.open_project_updates();
        } else if self.chat_header.badges[Badge::Handler as usize].contains(at) {
            let target = self
                .selected
                .as_ref()
                .and_then(|id| self.header_handler_target(id));
            if target.is_some() && target == self.chat_header.painted_handler {
                self.open_direct_details();
            }
        } else if self.chat_header.workspace.contains(at) {
            if let Some(id) = self.selected.clone() {
                self.open_workspace_identity(&id);
            }
        } else if self.chat_header.identity.contains(at) || self.chat_header.usage.contains(at) {
            self.open_identity_usage();
        } else if self.chat_header.buttons[Control::Root.index()].contains(at) {
            self.open_director_picker();
        } else if self.chat_header.buttons[Control::Project.index()].contains(at) {
            self.open_project_desk();
        } else {
            return false;
        }
        true
    }

    /// Paint recipient before telemetry. Commit hit targets from the actual
    /// lines, not from an untruncated or previous-width layout.
    /// Desk is a navigation surface, not the active chat. Keep the existing
    /// clickable director and project controls without painting chat telemetry.
    pub(super) fn desk_navigation_line(&mut self, area: Rect, agent: &AgentRow) -> Line<'static> {
        self.chat_header.layout = Some(area);
        self.chat_header.painted_recipient = Some(agent.id.clone());
        self.chat_header.painted_root = self.chat_root();
        self.navigation_line(area, agent, None, false).0
    }

    pub(super) fn chat_header_lines(&mut self, area: Rect, agent: &AgentRow) -> Vec<Line<'static>> {
        self.chat_header.layout = Some(area);
        self.chat_header.painted_recipient = Some(agent.id.clone());
        self.chat_header.painted_root = self.chat_root();
        let width = usize::from(area.width);
        if width == 0 || area.height == 0 {
            return Vec::new();
        }
        let mut lines = Vec::new();
        let current = self.telemetry_current();
        let mode = if self.chat_all_activity() {
            "All"
        } else {
            "Quiet"
        };
        let model = super::chat_details::model_label(agent);
        let address = self
            .chat_header
            .tags
            .label(agent, &self.agents, width.saturating_sub(3));
        let address_width = 3 + address.width();
        let inline_model = area.height >= 3 && address_width + model.width() + 2 <= width;
        // Short heights save the last metadata row for context/cost instead
        // of separating the model from the address.
        let split_model = !inline_model && area.height >= 4;
        let model_end = if inline_model {
            address_width + model.width() + 2
        } else if split_model {
            model.width()
        } else {
            address_width
        };
        let inline_mode = model_end + mode.width() < width;
        let (usage, state) = usage_lines(agent, current, width);
        let has_rule = area.height
            > 3 + u16::from(split_model)
                + u16::from(state.is_some())
                + u16::from(super::has_header_location(agent));
        let overflow = if area.height >= 2 {
            let (nav, overflow) =
                self.navigation_line(area, agent, (!inline_mode).then_some(mode), has_rule);
            lines.push(nav);
            overflow
        } else {
            Vec::new()
        };

        let mut address_line = vec![
            Span::styled("To ", theme::MUTED),
            Span::styled(address, theme::OWNER),
        ];
        if address_width <= width {
            self.chat_header.identity =
                Rect::new(area.x, area.y + lines.len() as u16, address_width as u16, 1);
        }
        if inline_model {
            address_line.extend([Span::raw("  "), Span::raw(model.clone())]);
        }
        let mode_spans = || {
            [
                Span::raw(" ".repeat(width.saturating_sub(model_end + mode.width()))),
                Span::styled(mode, theme::MUTED),
            ]
        };
        if inline_mode && !split_model {
            address_line.extend(mode_spans());
        }
        lines.push(wrap::truncate(Line::from(address_line), width));
        if split_model {
            let mut cells = vec![Span::raw(shorten_name(&model, width))];
            if inline_mode {
                cells.extend(mode_spans());
            }
            lines.push(Line::from(cells));
        }
        if lines.len() < usize::from(area.height) {
            if usage.width() <= width {
                self.chat_header.usage =
                    Rect::new(area.x, area.y + lines.len() as u16, usage.width() as u16, 1);
            }
            lines.push(wrap::truncate(usage, width));
            if lines.len() < usize::from(area.height)
                && let Some(state) = state
            {
                lines.push(wrap::truncate(state, width));
            }
        }
        if lines.len() < usize::from(area.height)
            && let Some(stage) = self.lightweight_stage_label(&agent.id)
        {
            lines.push(wrap::truncate(Line::styled(stage, theme::MUTED), width));
        } else if lines.len() < usize::from(area.height) && super::has_header_location(agent) {
            let workspace = super::workspace_header_label(agent);
            let location = location_line(
                workspace.as_deref(),
                &agent.cwd,
                self.popup.home.as_deref(),
                width,
            );
            self.chat_header.workspace = Rect::new(
                area.x,
                area.y + lines.len() as u16,
                location.width() as u16,
                1,
            );
            lines.push(location);
        }
        if lines.len() < usize::from(area.height) {
            let y = area.y + lines.len() as u16;
            let mut rule = Vec::new();
            let mut x = width
                - overflow
                    .iter()
                    .map(|(badge, label, _)| label.width() + header_badge_gap(*badge, label))
                    .sum::<usize>();
            if x > 0 {
                rule.push(Span::styled("─".repeat(x), theme::MUTED));
            }
            for badge in overflow {
                self.append_header_badge(&mut rule, area.x, y, &mut x, badge);
            }
            lines.push(Line::from(rule));
        }
        lines
    }

    /// Number of rows wanted before an optional workspace line and rule.
    pub(super) fn chat_header_metadata_rows(&self, agent: &AgentRow, width: u16) -> u16 {
        let width = usize::from(width);
        let name = self
            .chat_header
            .tags
            .label(agent, &self.agents, width.saturating_sub(3));
        let split_model =
            name.width() + super::chat_details::model_label(agent).width() + 5 > width;
        let (_, state) = usage_lines(agent, self.telemetry_current(), width);
        3 + u16::from(split_model) + u16::from(state.is_some())
    }

    // A command chooser may retain a different lead while this header still
    // shows the actual chat. Never let that scope borrow its badge.
    pub(super) fn header_handler_target(&self, id: &AgentId) -> Option<AgentId> {
        if self.desk_is_open() {
            return None;
        }
        let target = self.desk_project_target()?;
        let visible = self.project_lead_for(&self.desk_root()?, id)?;
        (target == visible).then_some(target)
    }

    fn append_header_badge(
        &mut self,
        spans: &mut Vec<Span<'static>>,
        start: u16,
        y: u16,
        x: &mut usize,
        (badge, label, style): HeaderBadge,
    ) {
        let gap = header_badge_gap(badge, &label);
        let len = label.width();
        if let Some(badge) = badge {
            self.chat_header.badges[badge as usize] =
                Rect::new(start + (*x + gap) as u16, y, len as u16, 1);
        }
        spans.extend([Span::raw(" ".repeat(gap)), Span::styled(label, style)]);
        *x += len + gap;
    }

    fn navigation_line(
        &mut self,
        area: Rect,
        agent: &AgentRow,
        mode: Option<&str>,
        has_rule: bool,
    ) -> (Line<'static>, Vec<HeaderBadge>) {
        let width = usize::from(area.width);
        let root = self.chat_header.painted_root.as_ref();
        let director_row = root.and_then(|id| self.agents.iter().find(|row| &row.id == id));
        let project_row = root.and_then(|id| self.project_child(id, &agent.id));
        let history_gap = project_row.is_some_and(|row| self.project_history_incomplete(&row.id));
        // Desk shows per-lead history gaps itself.
        let history_mark = if history_gap && !self.desk_is_open() {
            "! "
        } else {
            ""
        };
        let location = self.desk_location_label().map(|label| safe_inline(&label));
        let has_root = self.has_directors_control();
        let has_project = self.has_projects_control();
        let fallback = if root.is_some() { "General" } else { "Desk" };
        let visible_width = |row: Option<&AgentRow>, fallback: &str| {
            row.map_or(fallback.width(), |r| {
                self.chat_header.tags.label(r, &self.agents, width).width()
            })
        };
        let root_width = visible_width(director_row, "Directors") + 4;
        let project_width = location.as_deref().map_or_else(
            || visible_width(project_row, fallback),
            UnicodeWidthStr::width,
        ) + 4
            + history_mark.width();
        let nav_width = usize::from(has_root) * root_width.min(width / 2)
            + usize::from(has_root && has_project)
            + usize::from(has_project) * project_width;
        let mut kept = Vec::new();
        let mut badge_width = 0;
        if let Some(mode) = mode.filter(|mode| width >= mode.width() + 6) {
            kept.push((None, mode.to_owned(), theme::MUTED));
            badge_width = mode.width() + 2;
        }
        let nav_reserve = nav_width.min(if has_rule { width } else { width * 2 / 3 });
        let mut badges = Vec::new();
        if !self.link.connected && self.link.problem.is_some() {
            badges.push((None, "! Offline".into(), theme::ATTENTION));
        }
        let handler_target = self.header_handler_target(&agent.id);
        if handler_target.is_some()
            && let Some(label) = self.direct_handler_label(&agent.id)
        {
            badges.push((Some(Badge::Handler), label.to_owned(), theme::ATTENTION));
        }
        let updates = self
            .desk_update_count()
            .filter(|count| *count > 0 && !(self.desk_is_open() && self.desk_on_updates()));
        let update_label = updates.map(|count| format!("Updates {count}"));
        let count = self.inbox_count();
        if count > 0 {
            let label = format!("◆ Inbox {count}");
            let crowded = update_label.as_ref().is_some_and(|updates| {
                let other_width: usize = badges.iter().map(|(_, label, _)| label.width() + 2).sum();
                other_width + label.width() + updates.width() + 4 > width
            });
            badges.push((
                Some(Badge::Inbox),
                if crowded {
                    format!("Inbox {count}")
                } else {
                    label
                },
                theme::FOOTER_BADGE,
            ));
        }
        if let Some(label) = update_label {
            badges.push((Some(Badge::Updates), label, UPDATES_PILL));
        }
        let mut overflow = Vec::new();
        let mut overflow_width = 0;
        for (badge, mut label, style) in badges {
            let nav_room = width.saturating_sub(nav_reserve + badge_width);
            let rule_room = if has_rule { width - overflow_width } else { 0 };
            let available_room = nav_room.max(rule_room);
            if matches!(badge, Some(Badge::Updates))
                && let Some(count) = updates
            {
                // Two colored pads and one plain separator. At the old compact
                // minimum, keep the count clickable rather than dropping it.
                // Prefer compact text to clipping a navigation control on a single row.
                let beside_controls = width.saturating_sub(nav_width + badge_width);
                if label.width() + 3 > beside_controls.max(rule_room) {
                    label = format!("Upd {count}");
                }
                if label.width() + 3 <= available_room {
                    label = format!(" {label} ");
                }
            }
            let len = label.width() + header_badge_gap(badge, &label);
            if len <= nav_room {
                badge_width += len;
                kept.push((badge, label, style));
            } else if len <= rule_room {
                overflow_width += len;
                overflow.push((badge, label, style));
            }
        }
        let budget = width.saturating_sub(badge_width);
        let mut pills = Vec::new();
        let mut buttons = [Rect::default(); 2];
        let mut x = 0;
        for (control, available, row, fallback, prefix, style, focus) in [
            (
                Control::Root,
                has_root,
                director_row,
                "Directors",
                "",
                theme::SELECTED,
                Focus::Directors,
            ),
            (
                Control::Project,
                has_project,
                project_row,
                fallback,
                history_mark,
                PROJECT_PILL,
                Focus::Projects,
            ),
        ] {
            if !available {
                continue;
            }
            let cap = if control == Control::Root && has_project {
                root_width.min(budget / 2)
            } else {
                budget.saturating_sub(x)
            };
            let text = if cap < 6 + prefix.width() || budget < 12 {
                let glyph = match control {
                    Control::Root => "D",
                    Control::Project if !history_mark.is_empty() => "!",
                    Control::Project => "P",
                };
                if cap >= 2 {
                    format!("{glyph}▾")
                } else if cap == 1 {
                    glyph.into()
                } else {
                    continue;
                }
            } else {
                let name_room = cap.saturating_sub(4 + prefix.width());
                let name = if control == Control::Project
                    && let Some(location) = &location
                    && row.is_none_or(|agent| &agent.name != location)
                {
                    shorten_name(location, name_room)
                } else if let Some(row) = row {
                    self.chat_header.tags.label(row, &self.agents, name_room)
                } else {
                    shorten_name(fallback, name_room)
                };
                format!(" {prefix}{} ▾ ", shorten_name(&name, name_room))
            };
            let run_width = text.width();
            let style = if self.focus == focus {
                style.add_modifier(Modifier::UNDERLINED)
            } else {
                style
            };
            buttons[control.index()] = Rect::new(area.x + x as u16, area.y, run_width as u16, 1);
            x += run_width;
            pills.push(Span::styled(text, style));
            if x < budget {
                x += 1;
                pills.push(Span::raw(" "));
            }
        }
        self.chat_header.buttons = buttons;
        self.chat_header.painted_handler = handler_target;
        let filler = budget.saturating_sub(x);
        pills.push(Span::raw(" ".repeat(filler)));
        x += filler;
        for badge in kept {
            self.append_header_badge(&mut pills, area.x, area.y, &mut x, badge);
        }
        (wrap::truncate(Line::from(pills), width), overflow)
    }

    pub(super) fn draw_chat_picker(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(picker) = &mut self.chat_header.picker else {
            return;
        };
        let area = if area.width < 92 || area.height < 6 {
            area
        } else {
            centered_rect(88, 80, area)
        };
        let block = Block::bordered().border_style(theme::ACCENT);
        let inner = block.inner(area);
        picker.area = area;
        picker.rows = inner;
        let height = usize::from(inner.height);
        picker.scroll = picker
            .scroll
            .min(picker.entries.len().saturating_sub(height));
        if height > 0 {
            scroll_into_view(&mut picker.scroll, picker.index, height);
        }
        let picker = self.chat_header.picker.as_ref().expect("picker open");
        let mut lines: Vec<_> = picker
            .entries
            .iter()
            .enumerate()
            .skip(picker.scroll)
            .take(height)
            .map(|(index, id)| {
                let selected = index == picker.index;
                let marker = if selected { "› " } else { "  " };
                let selection_style = if selected {
                    theme::SELECTED
                } else {
                    Style::default()
                };
                let line = if let Some(agent) = self.picker_agent(id) {
                    let live = matches!(agent.lifecycle, Lifecycle::Running | Lifecycle::Starting);
                    let status = if live {
                        super::tree::status_label(agent).to_owned()
                    } else {
                        safe_inline(&super::tree::lifecycle_name(&agent.lifecycle))
                    };
                    let questions = self
                        .inbox
                        .requests
                        .iter()
                        .filter(|r| &r.agent_id == id)
                        .count();
                    let badge = if questions > 0 {
                        format!(" ?{questions}")
                    } else {
                        String::new()
                    };
                    let room =
                        usize::from(inner.width).saturating_sub(marker.width() + badge.width());
                    let display_name = safe_inline(&agent.name);
                    let status = if status.width() + 3 + display_name.width().min(16) <= room {
                        format!(" · {status}")
                    } else {
                        String::new()
                    };
                    let name = self.agent_label(id, room.saturating_sub(status.width()));
                    Line::styled(format!("{marker}{name}{status}{badge}"), selection_style)
                } else {
                    Line::styled(format!("{marker}Unavailable"), selection_style)
                };
                wrap::truncate(line, usize::from(inner.width))
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::styled("No directors yet · n new", theme::MUTED));
        }
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines).block(block.title(" Directors · n new · Esc back ")),
            area,
        );
    }
}
