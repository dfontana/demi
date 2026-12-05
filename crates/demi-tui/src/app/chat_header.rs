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

/// Preserve both ends of long agent names so common prefixes (like sibling
/// task names) don't make all their address labels look the same.
fn shorten_name(name: &str, width: usize) -> String {
    if name.width() <= width {
        return name.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let head_budget = (width - 1).div_ceil(2);
    let mut head = String::new();
    let mut head_width = 0;
    for part in name.graphemes(true) {
        let width = part.width();
        if head_width + width > head_budget {
            break;
        }
        head_width += width;
        head.push_str(part);
    }
    let tail_budget = width - 1 - head_width;
    let mut start = name.len();
    let mut used = 0;
    for (index, part) in name.grapheme_indices(true).rev() {
        if used + part.width() > tail_budget || index < head.len() {
            break;
        }
        start = index;
        used += part.width();
    }
    format!("{head}…{}", &name[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_names_keep_sibling_suffixes_and_graphemes() {
        assert_eq!(shorten_name("same-long-prefix-alpha", 10), "same-…lpha");
        assert_eq!(shorten_name("same-long-prefix-beta", 10), "same-…beta");
        assert_eq!(shorten_name("本次森林🗻", 5), "本…🗻");
        assert_eq!(shorten_name("abcdef", 1), "…");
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
fn project_status_style(agent: &AgentRow) -> Style {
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

const PROJECT_PILL: Style = Style::new()
    .fg(Color::Rgb(40, 105, 131)) // Rosé Pine Dawn pine
    .bg(Color::Rgb(250, 244, 237)) // Dawn base, shown as text under reverse video
    .add_modifier(Modifier::BOLD.union(Modifier::REVERSED));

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
    picker: Option<Picker>,
}

struct Picker {
    origin: Option<AgentId>,
    control: Control,
    root: Option<AgentId>,
    /// Snapshot by ID on entry: arrivals don't move the row under the cursor.
    entries: Vec<Entry>,
    visible: Vec<usize>,
    index: usize,
    scroll: usize,
    area: Rect,
    rows: Rect,
}

struct Entry {
    id: AgentId,
    root: Option<AgentId>,
    level: usize,
    expandable: bool,
    expanded: bool,
}

impl Entry {
    fn indent(&self, width: u16) -> usize {
        self.level
            .saturating_sub(usize::from(self.root.is_some()))
            .min(6)
            .min(usize::from(width) / 6)
            * 2
    }
}

impl Picker {
    fn refresh_visible(&mut self) {
        self.visible.clear();
        let mut folded_level = None;
        for (index, entry) in self.entries.iter().enumerate() {
            if folded_level.is_some_and(|level| entry.level > level) {
                continue;
            }
            self.visible.push(index);
            folded_level = (entry.expandable && !entry.expanded).then_some(entry.level);
        }
    }

    fn fold(&mut self, expand: bool) {
        let Some(&index) = self.visible.get(self.index) else {
            return;
        };
        let entry = &mut self.entries[index];
        if entry.expandable && entry.expanded != expand {
            entry.expanded = expand;
            self.refresh_visible();
            // The changed row remains visible at the same index. Stale mouse
            // coordinates must not select a different row before redraw.
            self.rows = Rect::default();
        }
    }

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
                .visible
                .len()
                .saturating_sub(usize::from(self.rows.height));
            self.scroll = self.scroll.saturating_add_signed(step).min(max_scroll);
        }
    }

    fn step(&mut self, offset: isize) {
        self.index = self
            .index
            .saturating_add_signed(offset)
            .min(self.visible.len().saturating_sub(1));
    }
}

impl ChatHeader {
    pub(super) fn is_open(&self) -> bool {
        self.picker.is_some()
    }

    pub(super) fn height(&self) -> Option<u16> {
        self.layout.map(|area| area.height)
    }

    pub(super) fn clear_buttons(&mut self) {
        self.buttons = [Rect::default(); 2];
    }

    pub(super) fn clear_picker_hits(&mut self) {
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
        self.chat_header
            .layout
            .is_none_or(|area| area.height >= 2 && area.width > 0)
            && self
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
                Focus::Directors => self.open_chat_picker(Control::Root),
                Focus::Projects => self.open_chat_picker(Control::Project),
                _ => {}
            },
            KeyCode::Esc => self.focus = Focus::Transcript,
            _ => return,
        }
        self.dirty = true;
    }

    pub(super) fn open_chat_shortcut(&mut self, directors: bool) {
        self.open_chat_picker(if directors {
            Control::Root
        } else {
            Control::Project
        });
    }

    fn open_chat_picker(&mut self, control: Control) {
        if !self.has_projects_control()
            || self.panels.active()
            || self.leader.is_some()
            || self.popup.model_picker_load.is_some()
            || self.popup.picker_load.is_some()
            // The retained submission can open a native panel when Commands returns.
            || self.popup.deferred_slash.is_some()
        {
            return;
        }
        let root = self.chat_root();
        match control {
            Control::Root => self.refresh_directors_new_in_picker(),
            Control::Project => {
                if let Some(root) = &root {
                    self.project_replies_changed(root.clone());
                }
            }
        }
        let (selected, mut entries): (_, Vec<_>) = match control {
            Control::Root => (
                root.clone(),
                self.director_roots()
                    .into_iter()
                    .map(|row| Entry {
                        id: row.id.clone(),
                        root: Some(row.id.clone()),
                        level: 0,
                        expandable: false,
                        expanded: false,
                    })
                    .collect(),
            ),
            Control::Project => {
                let rows = self.chat_rows();
                // Keep unrooted chats reachable even with directors present.
                // List the current director's hierarchy first, then unrooted chats.
                let scoped = rows
                    .iter()
                    .filter(|row| row.root.is_some() && row.root == root.as_ref());
                let unrooted = rows.iter().filter(|row| row.root.is_none());
                let entries = scoped
                    .chain(unrooted)
                    .map(|row| Entry {
                        id: row.row.id.clone(),
                        root: row.root.cloned(),
                        level: row.level,
                        expandable: false,
                        expanded: false,
                    })
                    .collect();
                (self.selected.clone(), entries)
            }
        };
        if entries.is_empty() {
            return;
        }
        if control == Control::Project {
            for index in 0..entries.len().saturating_sub(1) {
                let row = &entries[index];
                // General opens the director's own chat; the projects below
                // it are independent branches, not hidden by folding General.
                if row.root.as_ref() != Some(&row.id) && entries[index + 1].level > row.level {
                    entries[index].expandable = true;
                }
            }
        }
        let selected_index = entries
            .iter()
            .position(|row| Some(&row.id) == selected.as_ref());
        self.transcript_drag = None;
        let mut picker = Picker {
            control,
            root,
            origin: self.selected.clone(),
            entries,
            visible: Vec::new(),
            index: 0,
            scroll: 0,
            area: Rect::default(),
            rows: Rect::default(),
        };
        picker.refresh_visible();
        if let Some(index) = selected_index {
            // If the current recipient is hidden, highlight its folded ancestor
            // without changing the recipient or opening that branch.
            picker.index = picker
                .visible
                .partition_point(|&visible| visible <= index)
                .saturating_sub(1);
        }
        self.chat_header.picker = Some(picker);
        self.dirty = true;
    }

    fn picker_agent(&self, entry: &Entry) -> Option<&AgentRow> {
        self.agents
            .iter()
            .find(|row| row.id == entry.id)
            .filter(|_| self.director_root_for(&entry.id) == entry.root)
    }

    fn leave_chat_picker(&mut self, picker: &Picker) {
        // A push could have removed or replaced the old recipient while the
        // picker owned the keys. Don't drop straight into a different draft.
        if self.focus == Focus::Input && self.selected != picker.origin {
            self.focus = Focus::Transcript;
        }
        self.dirty = true;
    }

    fn cancel_chat_picker(&mut self) {
        if let Some(picker) = self.chat_header.picker.take() {
            self.leave_chat_picker(&picker);
        }
    }

    fn choose_chat(&mut self) {
        let Some(picker) = self.chat_header.picker.take() else {
            return;
        };
        let Some(entry) = picker
            .visible
            .get(picker.index)
            .map(|&index| &picker.entries[index])
        else {
            return;
        };
        let id = &entry.id;
        if self.picker_agent(entry).is_none() {
            self.leave_chat_picker(&picker);
            self.notice(
                super::message::Severity::Warning,
                "Chat is no longer available",
            );
        } else {
            if picker.control == Control::Project {
                // General deliberately selects the director, not whichever
                // descendant the root switch would have restored.
                self.selected = Some(id.clone());
            } else {
                self.select_director_thread(id);
            }
            self.focus = Focus::Transcript;
            self.sync_editor_agent();
        }
        self.dirty = true;
    }

    pub(super) fn route_chat_picker_key(&mut self, key: KeyEvent) -> bool {
        let Some(picker) = &mut self.chat_header.picker else {
            return false;
        };
        if key.modifiers.is_empty() {
            match key.code {
                KeyCode::Esc => self.cancel_chat_picker(),
                KeyCode::Up | KeyCode::Char('k') => picker.step(-1),
                KeyCode::Down | KeyCode::Char('j') => picker.step(1),
                KeyCode::Left => picker.fold(false),
                KeyCode::Right => picker.fold(true),
                KeyCode::Enter => self.choose_chat(),
                _ => {}
            }
        }
        self.dirty = true;
        true
    }

    pub(super) fn chat_header_mouse(&mut self, kind: MouseEventKind, at: Position) -> bool {
        if let Some(picker) = &mut self.chat_header.picker {
            match kind {
                MouseEventKind::Down(MouseButton::Left) if picker.rows.contains(at) => {
                    let index = picker.scroll + usize::from(at.y - picker.rows.y);
                    if let Some(&entry_index) = picker.visible.get(index) {
                        let entry = &picker.entries[entry_index];
                        let disclosure_x = 2 + entry.indent(picker.rows.width);
                        picker.index = index;
                        if entry.expandable && usize::from(at.x - picker.rows.x) == disclosure_x {
                            picker.fold(!entry.expanded);
                            self.dirty = true;
                        } else {
                            self.choose_chat();
                        }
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
            || matches!(self.focus, Focus::Inbox | Focus::Board)
        {
            return false;
        }
        for control in [Control::Root, Control::Project] {
            if self.chat_header.buttons[control.index()].contains(at) {
                self.open_chat_picker(control);
                return true;
            }
        }
        false
    }

    /// The two controls precede the address. At phone widths the address
    /// can take row two; optional model/status text follows it, never precedes it.
    pub(super) fn chat_header_lines(
        &mut self,
        area: Rect,
        agent: &AgentRow,
        mut address: [Span<'static>; 2],
        model: Span<'static>,
        mut status: Vec<Span<'static>>,
    ) -> Vec<Line<'static>> {
        self.chat_header.layout = Some(area);
        let root = self.chat_root();
        let director = root
            .as_ref()
            .and_then(|root| self.agents.iter().find(|row| &row.id == root))
            .map_or("Directors", |row| row.name.as_str());
        let project_row = root
            .as_ref()
            .and_then(|root| self.project_child(root, &agent.id));
        let project = project_row.map_or(
            if root.is_some() {
                "General"
            } else {
                "Projects"
            },
            |row| row.name.as_str(),
        );
        let history_gap = project_row.is_some_and(|row| self.project_history_incomplete(&row.id));
        let project_new = match (root.as_ref(), project_row) {
            (Some(root), Some(lead)) => self.lead_has_new(root, &lead.id),
            (Some(root), None) if root == &agent.id => self.project_has_new(root),
            _ => false,
        };
        let project = if project_new {
            format!("New · {}", safe_inline(project))
        } else {
            safe_inline(project)
        };
        let controls: Vec<_> = [
            (
                Control::Root,
                safe_inline(director),
                theme::SELECTED,
                Focus::Directors,
                self.has_directors_control(),
            ),
            (
                Control::Project,
                project,
                PROJECT_PILL,
                Focus::Projects,
                self.has_projects_control(),
            ),
        ]
        .into_iter()
        .filter(|(_, _, _, _, available)| *available)
        .collect();
        let width = usize::from(area.width);
        let address_width: usize = address.iter().map(Span::width).sum();
        let controls_width: usize = controls
            .iter()
            .map(|(_, name, _, _, _)| Span::raw(name).width() + 5)
            .sum();
        let first_width = controls_width + address_width + model.width();
        let wrapped = area.height >= 2 && !controls.is_empty() && first_width > width;
        let gap = super::project_attention::PROJECT_HISTORY_GAP;
        if history_gap {
            status.insert(0, Span::styled(format!("{gap} · "), theme::ATTENTION));
        }
        let mut compact_status = if history_gap {
            vec![Span::styled(format!(" {gap}"), theme::ATTENTION)]
        } else {
            vec![Span::styled(
                format!(" {}", super::status_label(agent)),
                theme::MUTED,
            )]
        };
        if agent.workspace_stale {
            compact_status.push(Span::styled(" · stale", theme::ATTENTION));
        }
        let summary_width: usize = compact_status.iter().map(Span::width).sum();
        // With a wrapped address, keep status up with the controls so the
        // model name cannot push it out of view below.
        let show_summary = wrapped && width >= 24 && controls.len() * 6 + summary_width <= width;
        let budget = if show_summary {
            width - summary_width
        } else if wrapped {
            width
        } else {
            width.saturating_sub(address_width)
        };
        let mut pills = Vec::new();
        let mut x = 0;
        let compact = budget < controls.len() * 6;
        for (i, (control, name, style, focus, _)) in controls.iter().enumerate() {
            let mark_gap = *control == Control::Project && history_gap && wrapped && !show_summary;
            let style = if self.focus == *focus {
                style.add_modifier(Modifier::UNDERLINED)
            } else {
                *style
            };
            let text = if compact {
                // Retain both visibly focusable controls when even a padded
                // ellipsis would not fit. Each still owns its own hit target.
                let name = match (*control, project_new) {
                    (Control::Root, _) => "D",
                    (Control::Project, true) => "*",
                    (Control::Project, false) => "P",
                };
                if budget >= controls.len() * 2 {
                    if mark_gap {
                        format!("{name}!")
                    } else {
                        format!("{name}▾")
                    }
                } else if mark_gap {
                    "!".into()
                } else {
                    name.into()
                }
            } else {
                let remaining = controls.len() - i - 1;
                let mut name_width = budget.saturating_sub(x + remaining * 6 + 5);
                if remaining > 0 && controls_width > budget {
                    // Avoid letting a long director label consume the other pill.
                    name_width = name_width.min(budget.saturating_sub(10) / 2);
                }
                let gap_mark = if mark_gap && name_width > 1 {
                    "! "
                } else if mark_gap && name_width == 1 {
                    "!"
                } else {
                    ""
                };
                let name_width = name_width.saturating_sub(gap_mark.len());
                let label = if name_width == 0 {
                    String::new()
                } else if *control == Control::Project && project_new && name_width < 4 {
                    if name_width >= 3 {
                        "New".into()
                    } else {
                        "*".into()
                    }
                } else {
                    shorten_name(name, name_width)
                };
                format!(" {gap_mark}{label} ▾ ")
            };
            let pill = Span::styled(text, style);
            let pill_width = pill.width();
            self.chat_header.buttons[control.index()] =
                Rect::new(area.x + x as u16, area.y, pill_width as u16, 1);
            x += pill_width;
            pills.push(pill);
            if !compact {
                pills.push(Span::raw(" "));
                x += 1;
            }
        }
        let room = width.saturating_sub(if wrapped { 0 } else { x });
        if address_width > room {
            let name_room = room.saturating_sub(address[0].width());
            address[1].content = shorten_name(address[1].content.as_ref(), name_room).into();
        }
        let mut address = Vec::from(address);
        let address = if address_width <= room {
            address.push(model);
            Line::from(address)
        } else {
            wrap::truncate(Line::from(address), room)
        };
        if wrapped {
            if show_summary {
                pills.extend(compact_status);
            }
            vec![Line::from(pills), address]
        } else {
            pills.extend(address.spans);
            vec![Line::from(pills), Line::from(status)]
        }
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
            .min(picker.visible.len().saturating_sub(height));
        if height > 0 {
            scroll_into_view(&mut picker.scroll, picker.index, height);
        }
        let picker = self.chat_header.picker.as_ref().expect("picker open");
        let title = match (picker.control, picker.root.as_ref()) {
            (Control::Root, _) => " Directors ".to_owned(),
            (Control::Project, Some(root)) => {
                format!(" Projects · {} ", safe_inline(&self.agent_name(root)))
            }
            (Control::Project, None) => " Projects ".to_owned(),
        };
        let lines: Vec<_> = picker
            .visible
            .iter()
            .enumerate()
            .skip(picker.scroll)
            .take(height)
            .map(|(index, &entry_index)| {
                let entry = &picker.entries[entry_index];
                let id = &entry.id;
                let selected = index == picker.index;
                let marker = if selected { "› " } else { "  " };
                let selection_style = if selected {
                    theme::SELECTED
                } else {
                    Style::default()
                };
                let line = if let Some(agent) = self.picker_agent(entry) {
                    let (prefix, name) = match (picker.control, entry.root.as_ref()) {
                        (Control::Project, Some(root)) if root == id => {
                            ("D ".into(), "General".into())
                        }
                        (Control::Project, _) => {
                            let indent = " ".repeat(entry.indent(inner.width));
                            let disclosure = match (entry.expandable, entry.expanded) {
                                (true, true) => '▾',
                                (true, false) => '▸',
                                _ => '·',
                            };
                            (format!("{indent}{disclosure} "), safe_inline(&agent.name))
                        }
                        (Control::Root, _) => (String::new(), safe_inline(&agent.name)),
                    };
                    let live = matches!(agent.lifecycle, Lifecycle::Running | Lifecycle::Starting);
                    let status = if live {
                        super::status_label(agent).to_owned()
                    } else {
                        super::tree::lifecycle_name(&agent.lifecycle)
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
                    let has_new = match picker.control {
                        Control::Project => entry
                            .root
                            .as_ref()
                            .is_some_and(|root| self.lead_has_new(root, id)),
                        Control::Root => self.project_has_new(id),
                    };
                    let new_badge = if has_new { " New" } else { "" };
                    let room = usize::from(inner.width).saturating_sub(
                        marker.width() + prefix.width() + badge.width() + new_badge.width(),
                    );
                    let gap_badge = if picker.control == Control::Project
                        && self.project_history_incomplete(id)
                    {
                        let full = format!(" · {}", super::project_attention::PROJECT_HISTORY_GAP);
                        if room >= full.width() + name.width().min(8) {
                            full
                        } else {
                            " !".into()
                        }
                    } else {
                        String::new()
                    };
                    let room = room.saturating_sub(gap_badge.width());
                    let status = if status.width() + 3 + name.width().min(16) <= room {
                        format!(" · {status}")
                    } else {
                        String::new()
                    };
                    let name = shorten_name(&name, room.saturating_sub(status.width()));
                    if picker.control == Control::Project {
                        let name_style = if selected || live {
                            selection_style
                        } else {
                            theme::MUTED
                        };
                        Line::from(vec![
                            Span::styled(format!("{marker}{prefix}{name}"), name_style),
                            Span::styled(new_badge, theme::ATTENTION_BOLD),
                            Span::styled(gap_badge, theme::ATTENTION),
                            Span::styled(status, project_status_style(agent)),
                            Span::styled(badge, theme::ATTENTION_BOLD),
                        ])
                    } else if has_new {
                        Line::from(vec![
                            Span::styled(
                                format!("{marker}{prefix}{name}{status}{badge}"),
                                selection_style,
                            ),
                            Span::styled(new_badge, theme::ATTENTION_BOLD),
                        ])
                    } else {
                        Line::styled(
                            format!("{marker}{prefix}{name}{status}{badge}"),
                            selection_style,
                        )
                    }
                } else {
                    Line::styled(format!("{marker}Unavailable"), selection_style)
                };
                wrap::truncate(line, usize::from(inner.width))
            })
            .collect();
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(lines).block(block.title(title)), area);
    }
}
