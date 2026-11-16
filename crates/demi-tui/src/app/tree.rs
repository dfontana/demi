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

    pub(super) fn focus_director(&mut self) {
        if let Some(a) = self.agents.iter().find(|a| a.role == Role::Director) {
            self.selected = Some(a.id.clone());
        }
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
        let items: Vec<ListItem<'static>> = rows
            .iter()
            .skip(tree_scroll)
            .take(inner.height as usize)
            .map(
                |&TreeRow {
                     row: agent,
                     level,
                     has_children,
                 }| {
                    let disclosure = if has_children {
                        if self.collapsed.contains(&agent.id) {
                            "▸"
                        } else {
                            "▾"
                        }
                    } else {
                        "·"
                    };
                    let selected = self.selected.as_ref() == Some(&agent.id);
                    let tool = if selected {
                        self.transcript.view.running_tool()
                    } else {
                        None
                    };
                    ListItem::new(tree_row(
                        agent,
                        level,
                        disclosure,
                        tool,
                        selected,
                        inner.width as usize,
                    ))
                },
            )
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

/// One tree row: keep a recognizable name and selection before optional
/// activity detail. Open questions, cost and context are retained before a
/// long status/tool name is allowed to consume their space.
fn tree_row(
    agent: &AgentRow,
    level: usize,
    disclosure: &str,
    tool: Option<&str>,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let live = matches!(agent.lifecycle, Lifecycle::Running | Lifecycle::Starting);
    let (word, word_style) = if live {
        let word = match (agent.status, tool, &agent.last_activity) {
            (RunStatus::Tool, Some(tool), _) => tool.to_owned(),
            (RunStatus::Thinking | RunStatus::Tool, _, Some(activity)) => activity.summary.clone(),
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
    let usage = agent.usage.as_ref();
    let percent = usage
        .and_then(|u| u.context.as_ref()?.percent)
        .map(|p| Span::styled(format!(" {p:.0}%"), theme::MUTED));
    let cost = usage
        .and_then(|u| u.cost_usd)
        .map(|cost| Span::styled(format!(" {}", dollars(cost)), theme::MUTED));
    let requests = (agent.open_requests > 0)
        .then(|| Span::styled(format!(" ?{}", agent.open_requests), theme::ATTENTION_BOLD));

    // Identity wins over optional metadata; keep the glyph and question badge
    // alongside it, reducing indentation first when the row is tight.
    let name_width = Line::from(agent.name.as_str()).width();
    let fixed_width = 6 + requests.as_ref().map_or(0, Span::width);
    let min_name_width = name_width.min(width.saturating_sub(fixed_width)).max(1);
    let indent_width = level
        .saturating_mul(2)
        .min(width.saturating_sub(min_name_width.saturating_add(fixed_width)));
    let director_mark = if agent.role == Role::Director {
        "D"
    } else {
        " "
    };
    let prefix = format!(
        "{}{} {director_mark} ",
        " ".repeat(indent_width),
        disclosure
    );
    let full_name = format!("{prefix}{}", agent.name);
    let name_floor = Span::raw(prefix.clone()).width() + min_name_width;
    let meta_budget = width.saturating_sub(name_floor.saturating_add(1));

    // After the name, prioritize questions, cost and context over activity
    // prose. The glyph still conveys state when its word does not fit.
    let glyph = Span::raw(status_glyph(agent).to_owned());
    let mut used = glyph.width();
    let mut fit = |span: Option<Span<'static>>| {
        span.filter(|span| used + span.width() <= meta_budget)
            .inspect(|span| used += span.width())
    };
    let requests = fit(requests);
    let cost = fit(cost);
    let percent = fit(percent);
    let word_budget = meta_budget.saturating_sub(used.saturating_add(1));
    let word = (word_budget >= 3).then(|| {
        demi_render::wrap::truncate(Line::from(Span::styled(word, word_style)), word_budget)
    });

    let mut meta_spans = vec![glyph];
    if let Some(word) = word {
        meta_spans.push(Span::raw(" "));
        meta_spans.extend(word.spans);
    }
    meta_spans.extend(percent);
    meta_spans.extend(cost);
    meta_spans.extend(requests);
    let meta = Line::from(meta_spans);
    let name_room = width.saturating_sub(meta.width().saturating_add(1));
    let name = demi_render::wrap::truncate(Line::from(full_name), name_room);
    let name_style = if selected {
        theme::SELECTED
    } else if live {
        Style::default()
    } else {
        theme::MUTED
    };
    let pad = width.saturating_sub(name.width() + meta.width()).max(1);
    let mut spans: Vec<Span<'static>> = name
        .spans
        .into_iter()
        .map(|s| s.patch_style(name_style))
        .collect();
    spans.push(Span::raw(" ".repeat(pad)));
    spans.extend(meta.spans);
    demi_render::wrap::truncate(Line::from(spans), width)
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

/// The `interrupted` agents in Resume-all order (DESIGN §4): directors
/// first, then workers by most recent activity.
pub fn resume_all_order(rows: &[AgentRow]) -> Vec<AgentId> {
    let mut rows: Vec<&AgentRow> = rows
        .iter()
        .filter(|r| matches!(r.lifecycle, Lifecycle::Interrupted { .. }))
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
