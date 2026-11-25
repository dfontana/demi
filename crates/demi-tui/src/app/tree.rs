use super::text::dollars;
use super::{App, Focus, scroll_into_view};
use demi_protocol::agent::{AgentRow, Lifecycle, Role, RunStatus, StopReason};
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;

/// One row of the agent tree as drawn.
pub(super) struct TreeRow<'a> {
    pub(super) row: &'a AgentRow,
    pub(super) level: usize,
    pub(super) has_children: bool,
}

impl App {
    pub(super) fn move_tree(&mut self, step: isize) {
        let visible = self.visible_agents();
        if visible.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|id| visible.iter().position(|tree| &tree.row.id == id))
            .unwrap_or(0);
        let next = if step < 0 {
            current.saturating_sub(step.unsigned_abs())
        } else {
            current.saturating_add(step as usize).min(visible.len() - 1)
        };
        self.selected = Some(visible[next].row.id.clone());
        self.clamp_tree_scroll();
    }

    pub(super) fn jump_needing_input(&mut self, forward: bool) {
        let visible = self.visible_agents();
        let candidates: Vec<_> = visible
            .iter()
            .filter(|tree| tree.row.open_requests > 0 || tree.row.status == RunStatus::WaitingInput)
            .collect();
        if candidates.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|id| candidates.iter().position(|tree| &tree.row.id == id));
        let next = match (current, forward) {
            (None, _) => 0,
            (Some(i), true) => (i + 1) % candidates.len(),
            (Some(i), false) => (i + candidates.len() - 1) % candidates.len(),
        };
        self.selected = Some(candidates[next].row.id.clone());
    }

    /// Cycle through independent director roots, restoring the last focused
    /// agent in each root's tree. A single root retains the previous `g`
    /// behavior and focuses that director.
    pub(super) fn focus_director(&mut self) {
        let roots: Vec<AgentId> = self
            .director_roots()
            .into_iter()
            .map(|root| root.id.clone())
            .collect();
        if roots.is_empty() {
            return;
        }
        let current_root = self
            .selected
            .as_ref()
            .and_then(|selected| self.director_root_for(selected));
        if roots.len() == 1 {
            if let (Some(selected), Some(root)) = (self.selected.as_ref(), current_root.as_ref()) {
                self.root_selection.insert(root.clone(), selected.clone());
            }
            self.selected = Some(roots[0].clone());
            self.clamp_tree_scroll();
            return;
        }
        let next = current_root
            .as_ref()
            .and_then(|current| roots.iter().position(|root| root == current))
            .map_or(0, |index| (index + 1) % roots.len());
        self.select_director_thread(&roots[next]);
    }

    /// Select a root thread. Re-selecting the current root preserves its
    /// focused descendant; switching roots remembers and restores each tree's
    /// last selected agent.
    pub(super) fn select_director_thread(&mut self, root: &AgentId) {
        if !self.director_roots().iter().any(|row| &row.id == root)
            && self.pending_root_focus.as_ref() != Some(root)
        {
            return;
        }
        let current_root = self
            .selected
            .as_ref()
            .and_then(|selected| self.director_root_for(selected));
        if current_root.as_ref() == Some(root) {
            return;
        }
        if let (Some(current), Some(selected)) = (current_root, self.selected.as_ref()) {
            self.root_selection.insert(current, selected.clone());
        }
        let remembered = self
            .root_selection
            .get(root)
            .filter(|selected| self.director_root_for(selected).as_ref() == Some(root))
            .cloned();
        self.selected = Some(remembered.unwrap_or_else(|| root.clone()));
        self.clamp_tree_scroll();
    }

    pub(super) fn director_roots(&self) -> Vec<&AgentRow> {
        let mut roots: Vec<_> = self
            .agents
            .iter()
            .filter(|agent| agent.role == Role::Director && agent.parent_id.is_none())
            .collect();
        roots.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        roots
    }

    pub(super) fn director_root_for(&self, id: &AgentId) -> Option<AgentId> {
        let by_id: HashMap<&AgentId, &AgentRow> =
            self.agents.iter().map(|agent| (&agent.id, agent)).collect();
        let mut row = by_id.get(id).copied();
        for _ in 0..self.agents.len() {
            match row {
                Some(root) if root.role == Role::Director && root.parent_id.is_none() => {
                    return Some(root.id.clone());
                }
                Some(agent) => {
                    row = agent
                        .parent_id
                        .as_ref()
                        .and_then(|parent| by_id.get(parent).copied());
                }
                None => return None,
            }
        }
        None
    }

    fn selected_has_children(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|id| self.agents.iter().any(|a| a.parent_id.as_ref() == Some(id)))
    }

    pub(super) fn fold_tree_row(&mut self, fold: bool) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        if !self.selected_has_children() {
            return;
        }
        if fold {
            self.collapsed.insert(id);
        } else {
            self.collapsed.remove(&id);
        }
    }

    pub(super) fn toggle_tree_row(&mut self) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        if self.selected_has_children() && !self.collapsed.remove(&id) {
            self.collapsed.insert(id);
        }
    }

    /// The tree as drawn: each root, then its children in natural name
    /// order, skipping what a collapsed row hides. A row whose parent is
    /// unknown (or in a cycle) still shows, after the rooted rows.
    pub(super) fn visible_agents(&self) -> Vec<TreeRow<'_>> {
        let by_id: HashMap<&AgentId, &AgentRow> =
            self.agents.iter().map(|agent| (&agent.id, agent)).collect();
        let mut children: HashMap<Option<&AgentId>, Vec<&AgentRow>> = HashMap::new();
        for agent in &self.agents {
            children
                .entry(agent.parent_id.as_ref())
                .or_default()
                .push(agent);
        }
        for siblings in children.values_mut() {
            siblings.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        }
        // Parent walks stop after one step per agent, which only a cycle reaches.
        let limit = self.agents.len();
        let parent_of = |id: &AgentId| by_id.get(id).and_then(|row| row.parent_id.as_ref());
        let level = |row: &AgentRow| {
            let mut parent = row.parent_id.as_ref().filter(|id| by_id.contains_key(id));
            let mut level = 0;
            while let Some(id) = parent
                && level < limit
            {
                level += 1;
                parent = parent_of(id).filter(|id| by_id.contains_key(id));
            }
            level
        };
        let hidden = |row: &AgentRow| {
            let mut parent = row.parent_id.as_ref();
            for _ in 0..limit {
                let Some(id) = parent else {
                    return false;
                };
                if self.collapsed.contains(id) {
                    return true;
                }
                parent = parent_of(id);
            }
            false
        };

        let mut out = Vec::with_capacity(self.agents.len());
        let mut visited = HashSet::new();
        fn append<'a>(
            row: &'a AgentRow,
            children: &HashMap<Option<&AgentId>, Vec<&'a AgentRow>>,
            app: &App,
            level: &dyn Fn(&AgentRow) -> usize,
            visited: &mut HashSet<&'a AgentId>,
            out: &mut Vec<TreeRow<'a>>,
        ) {
            if !visited.insert(&row.id) {
                return;
            }
            let below = children.get(&Some(&row.id));
            out.push(TreeRow {
                row,
                level: level(row),
                has_children: below.is_some(),
            });
            if !app.collapsed.contains(&row.id) {
                for child in below.into_iter().flatten() {
                    append(child, children, app, level, visited, out);
                }
            }
        }
        for root in children.get(&None).into_iter().flatten() {
            append(root, &children, self, &level, &mut visited, &mut out);
        }
        for row in &self.agents {
            if !visited.contains(&row.id) && !hidden(row) {
                append(row, &children, self, &level, &mut visited, &mut out);
            }
        }
        out
    }

    pub(super) fn clamp_tree_scroll(&mut self) {
        let len = self.visible_agents().len();
        self.tree_scroll = self.tree_scroll.min(len.saturating_sub(1));
    }

    pub(super) fn draw_tree(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let block = Block::default()
            .title(format!(" Agents · inbox {} ", self.inbox.requests.len()))
            .borders(Borders::ALL)
            .border_style(if self.focus == Focus::Tree {
                theme::ACCENT
            } else {
                theme::MUTED
            });
        let inner = block.inner(area);
        let rows = self.visible_agents();
        let max_scroll = rows.len().saturating_sub(inner.height as usize);
        let mut tree_scroll = self.tree_scroll.min(max_scroll);
        if !self.tree_free_scroll
            && let Some(selected) = self.selected.as_ref()
            && let Some(index) = rows.iter().position(|tree| &tree.row.id == selected)
        {
            scroll_into_view(&mut tree_scroll, index, inner.height as usize);
        }
        let width = inner.width as usize;
        let cells: Vec<RowCells> = rows
            .iter()
            .map(|tree| {
                let selected = self.selected.as_ref() == Some(&tree.row.id);
                let tool = if selected {
                    self.transcript.view.running_tool()
                } else {
                    None
                };
                let disclosure = match (tree.has_children, self.collapsed.contains(&tree.row.id)) {
                    (false, _) => "·",
                    (true, true) => "▸",
                    (true, false) => "▾",
                };
                RowCells::new(tree, disclosure, tool, selected, width)
            })
            .collect();
        // Columns are sized over every visible row, not just the drawn
        // ones, so scrolling never shifts them.
        let columns = Columns::fit(&cells, width);
        let block = match cells.iter().find(|cells| cells.selected) {
            // A truncated selected name is shown whole on the bottom border.
            Some(cells) if columns.truncates(cells) => block.title_bottom(
                demi_render::wrap::truncate(Line::from(format!(" {} ", cells.name)), width)
                    .patch_style(theme::SELECTED),
            ),
            _ => block,
        };
        let items: Vec<ListItem<'static>> = cells
            .iter()
            .skip(tree_scroll)
            .take(inner.height as usize)
            .map(|cells| ListItem::new(columns.line(cells, width)))
            .collect();
        self.tree_scroll = tree_scroll;
        frame.render_widget(List::new(items).block(block), area);
    }
}

/// The agent is launching or mid-turn: the footer spinner animates for it.
pub(super) fn working(row: &AgentRow) -> bool {
    match row.lifecycle {
        Lifecycle::Starting => true,
        Lifecycle::Running => row.status == RunStatus::Starting || row.status.is_working(),
        _ => false,
    }
}

pub(super) fn status_glyph(row: &AgentRow) -> &'static str {
    match row.status {
        RunStatus::Starting => theme::AGENT_STARTING_GLYPH,
        RunStatus::Idle => theme::AGENT_IDLE_GLYPH,
        RunStatus::Thinking => theme::AGENT_THINKING_GLYPH,
        RunStatus::Tool => theme::AGENT_TOOL_GLYPH,
        RunStatus::WaitingInput => theme::AGENT_WAITING_INPUT_GLYPH,
        RunStatus::Compacting => theme::AGENT_COMPACTING_GLYPH,
        RunStatus::Retrying => theme::AGENT_RETRYING_GLYPH,
        RunStatus::RateLimited => theme::AGENT_RATE_LIMITED_GLYPH,
        RunStatus::Error => theme::AGENT_ERROR_GLYPH,
    }
}

/// The status shown for an agent: a failed agent never ran a turn, so it
/// reads `failed` rather than its initial turn status.
pub(super) fn status_label(agent: &AgentRow) -> &'static str {
    match agent.lifecycle {
        Lifecycle::Failed { .. } => "failed",
        _ => status_name(agent.status),
    }
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::WaitingInput => "waiting input",
        RunStatus::RateLimited => "rate limited",
        other => other.as_str(),
    }
}

/// Name cells kept, at the typical indent, before the optional cost,
/// context and activity columns.
const NAME_FLOOR: usize = 10;
/// Activity cells kept before cost and context: enough for `parked`,
/// `failed` or `think…`.
const WORD_FLOOR: usize = 6;

/// Cells of display width, summed per grapheme as `truncate` measures, so
/// fitting, clipping and padding agree.
fn cells_of(text: &str) -> usize {
    demi_render::wrap::truncate(Line::from(text.to_owned()), usize::MAX).width()
}

/// Indentation for a nesting level: two cells a level, capped at a fifth
/// of the row (at most 12) so deep nesting never pushes status off-screen.
/// Rows deeper than the cap share its indent.
fn indent_width(level: usize, width: usize) -> usize {
    level.saturating_mul(2).min((width / 5).clamp(2, 12))
}

/// One tree row's content before column layout.
struct RowCells {
    /// Indent, disclosure and director mark.
    prefix: String,
    name: String,
    name_style: Style,
    selected: bool,
    glyph: &'static str,
    glyph_style: Style,
    word: String,
    /// The word's width for column sizing: the selected row's running tool
    /// fits the column but doesn't size it, so selection never moves columns.
    word_need: usize,
    word_style: Style,
    percent: Option<String>,
    cost: Option<String>,
    requests: Option<String>,
}

impl RowCells {
    fn new(
        tree: &TreeRow<'_>,
        disclosure: &str,
        tool: Option<&str>,
        selected: bool,
        width: usize,
    ) -> Self {
        let agent = tree.row;
        let live = matches!(agent.lifecycle, Lifecycle::Running | Lifecycle::Starting);
        let (word, word_style) = if live {
            let word = match (agent.status, tool, &agent.last_activity) {
                (RunStatus::Tool, Some(tool), _) => tool.to_owned(),
                (RunStatus::Thinking | RunStatus::Tool, _, Some(activity)) => {
                    activity.summary.clone()
                }
                (status, _, _) => status_name(status).to_owned(),
            };
            (word, status_style(agent.status))
        } else {
            (
                lifecycle_name(&agent.lifecycle),
                lifecycle_style(&agent.lifecycle),
            )
        };
        // M3-02: the working copy was rewritten elsewhere; Demi updates it
        // before the next turn.
        let word = if agent.workspace_stale {
            format!("{word} stale")
        } else {
            word
        };
        // Turn status resets to idle when an agent fails or exits, so a
        // stopped row's glyph comes from its lifecycle when that needs
        // attention: the activity column may not fit.
        let (glyph, glyph_style) = match &agent.lifecycle {
            Lifecycle::Failed { .. } | Lifecycle::Interrupted { .. } => {
                (theme::AGENT_ERROR_GLYPH, word_style)
            }
            Lifecycle::Stopped(StopReason::RateLimited { .. }) => {
                (theme::AGENT_RATE_LIMITED_GLYPH, word_style)
            }
            _ => (status_glyph(agent), Style::default()),
        };
        let word_need = match tool {
            Some(tool) if live && agent.status == RunStatus::Tool => {
                cells_of(&word) - cells_of(tool) + cells_of(status_name(RunStatus::Tool))
            }
            _ => cells_of(&word),
        };
        let usage = agent.usage.as_ref();
        let director_mark = if agent.role == Role::Director {
            "D"
        } else {
            " "
        };
        Self {
            prefix: format!(
                "{}{disclosure} {director_mark} ",
                " ".repeat(indent_width(tree.level, width))
            ),
            name: agent.name.clone(),
            name_style: if selected {
                theme::SELECTED
            } else if live {
                Style::default()
            } else {
                theme::MUTED
            },
            selected,
            glyph,
            glyph_style,
            word,
            word_need,
            word_style,
            percent: usage
                .and_then(|u| u.context.as_ref()?.percent)
                .map(|p| format!(" {p:.0}%")),
            cost: usage
                .and_then(|u| u.cost_usd)
                .map(|cost| format!(" {}", dollars(cost))),
            requests: (agent.open_requests > 0).then(|| format!(" ?{}", agent.open_requests)),
        }
    }

    fn name_width(&self) -> usize {
        cells_of(&self.prefix) + cells_of(&self.name)
    }
}

/// Column widths shared by every row of the tree, so the status glyph,
/// activity, context, cost and question columns line up whatever the names.
///
/// A row reads `name… glyph activity… 34% $1.23 ?2`. The glyph and the
/// question badge always show; the name keeps [`NAME_FLOOR`] cells; then a
/// short activity word, cost, context, the rest of the name and the rest of
/// the activity take what is left, in that order. Leftover space pads the
/// name, keeping the status columns flush right.
struct Columns {
    name: usize,
    glyph: usize,
    word: usize,
    percent: usize,
    cost: usize,
    requests: usize,
}

impl Columns {
    fn fit(rows: &[RowCells], width: usize) -> Self {
        let widest = |cell: &dyn Fn(&RowCells) -> usize| rows.iter().map(cell).max().unwrap_or(0);
        let glyph = widest(&|row| cells_of(row.glyph)).max(1);
        let requests = widest(&|row| row.requests.as_deref().map_or(0, cells_of));
        let percent_need = widest(&|row| row.percent.as_deref().map_or(0, cells_of));
        let cost_need = widest(&|row| row.cost.as_deref().map_or(0, cells_of));
        let word_need = widest(&|row| row.word_need);
        let name_need = widest(&|row| row.name_width()).max(1);
        // The floor is for the typical (median) indent: a few deep rows
        // don't cost every row its metadata.
        let mut prefixes: Vec<usize> = rows.iter().map(|row| cells_of(&row.prefix)).collect();
        prefixes.sort_unstable();
        let prefix = prefixes.get(prefixes.len() / 2).copied().unwrap_or(0);

        let mut free = width.saturating_sub(1 + glyph + requests);
        let mut name = name_need.min(prefix + NAME_FLOOR).min(free);
        free -= name;
        // Each optional column shows whole or not at all; the activity word
        // also needs its separating space.
        let mut take = |need: usize| {
            let fits = need > 0 && need <= free;
            free -= if fits { need } else { 0 };
            if fits { need } else { 0 }
        };
        let mut word = take(word_need.min(WORD_FLOOR) + 1).saturating_sub(1);
        let cost = take(cost_need);
        let percent = take(percent_need);
        let grown = name_need.saturating_sub(name).min(free);
        name += grown;
        free -= grown;
        if word > 0 {
            let grown = word_need.saturating_sub(word).min(free);
            word += grown;
            free -= grown;
        }
        Self {
            name: name + free,
            glyph,
            word,
            percent,
            cost,
            requests,
        }
    }

    /// The row's name doesn't fit its column and shows an ellipsis.
    fn truncates(&self, row: &RowCells) -> bool {
        row.name_width() > self.name
    }

    fn line(&self, row: &RowCells, width: usize) -> Line<'static> {
        let name = demi_render::wrap::truncate(
            Line::from(format!("{}{}", row.prefix, row.name)),
            self.name,
        );
        let pad = |used: usize, column: usize| Span::raw(" ".repeat(column.saturating_sub(used)));
        let right = |text: &Option<String>, column: usize, style: Style| {
            let text = text.as_deref().unwrap_or("");
            Span::styled(format!("{text:>column$}"), style)
        };
        let name_used = name.width();
        let mut spans: Vec<Span<'static>> = name
            .spans
            .into_iter()
            .map(|span| span.patch_style(row.name_style))
            .collect();
        spans.push(pad(name_used, self.name));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(row.glyph, row.glyph_style));
        spans.push(pad(cells_of(row.glyph), self.glyph));
        if self.word > 0 {
            let word = demi_render::wrap::truncate(
                Line::from(Span::styled(row.word.clone(), row.word_style)),
                self.word,
            );
            let used = word.width();
            spans.push(Span::raw(" "));
            spans.extend(word.spans);
            spans.push(pad(used, self.word));
        }
        if self.percent > 0 {
            spans.push(right(&row.percent, self.percent, theme::MUTED));
        }
        if self.cost > 0 {
            spans.push(right(&row.cost, self.cost, theme::MUTED));
        }
        if self.requests > 0 {
            spans.push(right(&row.requests, self.requests, theme::ATTENTION_BOLD));
        }
        demi_render::wrap::truncate(Line::from(spans), width)
    }
}

/// Orders names with digit runs compared as numbers: `w2` before `w10`.
pub(super) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        let ord = if x.is_ascii_digit() && y.is_ascii_digit() {
            let run = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let (na, nb) = (run(a), run(b));
            let (da, db) = (
                a[..na].trim_start_matches('0'),
                b[..nb].trim_start_matches('0'),
            );
            let ord = da.len().cmp(&db.len()).then_with(|| da.cmp(db));
            a = &a[na..];
            b = &b[nb..];
            ord
        } else {
            a = &a[x.len_utf8()..];
            b = &b[y.len_utf8()..];
            x.cmp(&y)
        };
        if ord.is_ne() {
            return ord;
        }
    }
}

/// Interrupted and rate-limit-stopped agents in Resume-all order (DESIGN §4):
/// directors first, then workers by most recent activity.
pub fn resume_all_order(rows: &[AgentRow]) -> Vec<AgentId> {
    let mut rows: Vec<&AgentRow> = rows
        .iter()
        .filter(|r| {
            matches!(
                r.lifecycle,
                Lifecycle::Interrupted { .. } | Lifecycle::Stopped(StopReason::RateLimited { .. })
            )
        })
        .collect();
    rows.sort_by_key(|r| {
        (
            r.role != Role::Director,
            std::cmp::Reverse(r.last_activity.as_ref().map(|a| a.at)),
        )
    });
    rows.into_iter().map(|r| r.id.clone()).collect()
}

fn status_style(status: RunStatus) -> Style {
    match status {
        RunStatus::Idle => theme::MUTED,
        RunStatus::Error => theme::ERROR,
        RunStatus::WaitingInput | RunStatus::RateLimited | RunStatus::Retrying => theme::ATTENTION,
        _ => theme::RUNNING,
    }
}

pub(super) fn lifecycle_name(lifecycle: &Lifecycle) -> String {
    match lifecycle {
        Lifecycle::Parked { auto: Some(info) } => {
            format!("auto-parked: idle {}m", info.idle_minutes)
        }
        Lifecycle::Stopped(StopReason::RateLimited { .. }) => "rate-limited".into(),
        Lifecycle::Interrupted { reason } => reason
            .as_deref()
            .and_then(|r| r.lines().next())
            .map_or("interrupted".into(), |r| format!("interrupted: {r}")),
        Lifecycle::Failed { message } => message
            .lines()
            .next()
            .filter(|m| !m.is_empty())
            .map_or("failed".into(), |m| format!("failed: {m}")),
        other => other.as_str().into(),
    }
}

fn lifecycle_style(lifecycle: &Lifecycle) -> Style {
    match lifecycle {
        Lifecycle::Failed { .. } => theme::FAILURE,
        Lifecycle::Interrupted { .. } | Lifecycle::Stopped(_) => theme::ATTENTION,
        Lifecycle::Running => theme::OK,
        Lifecycle::Parked { .. } | Lifecycle::Exited => theme::MUTED,
        _ => theme::LIFECYCLE,
    }
}
