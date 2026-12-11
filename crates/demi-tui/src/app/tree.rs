use super::App;
use demi_protocol::agent::{AgentRow, Lifecycle, Role, RunStatus, StopReason};
use demi_protocol::ids::AgentId;
#[cfg(test)]
use demi_render::theme;
use std::collections::{HashMap, HashSet};

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;

pub(super) struct ChatRow<'a> {
    pub(super) row: &'a AgentRow,
    pub(super) root: Option<&'a AgentId>,
    pub(super) level: usize,
}

impl App {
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
        director_root_in(&by_id, id).map(|row| row.id.clone())
    }

    /// `None` means no activity in the selected director's verified tree.
    /// `Some(0)` means the director is working, but none of its descendants are.
    pub(super) fn director_tree_activity(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        let by_id: HashMap<&AgentId, &AgentRow> =
            self.agents.iter().map(|agent| (&agent.id, agent)).collect();
        let root = director_root_in(&by_id, selected)?;
        let workers = self
            .agents
            .iter()
            .filter(|row| {
                row.id != root.id
                    && working(row)
                    && director_root_in(&by_id, &row.id)
                        .is_some_and(|member_root| member_root.id == root.id)
            })
            .count();
        (workers > 0 || working(root)).then_some(workers)
    }

    /// Parent-first, naturally ordered real chats. Orphans and cycles have no
    /// director root, but their AgentIds still belong in the chooser.
    pub(super) fn chat_rows(&self) -> Vec<ChatRow<'_>> {
        let mut children = HashMap::<Option<&AgentId>, Vec<&AgentRow>>::new();
        let by_id: HashSet<_> = self.agents.iter().map(|r| &r.id).collect();
        for row in &self.agents {
            let parent = row.parent_id.as_ref().filter(|id| by_id.contains(id));
            children.entry(parent).or_default().push(row);
        }
        for siblings in children.values_mut() {
            siblings.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        }
        let mut out = Vec::with_capacity(self.agents.len());
        let mut visited = HashSet::new();
        let starts = children
            .get(&None)
            .into_iter()
            .flatten()
            .copied()
            .chain(&self.agents);
        for start in starts {
            let root =
                (start.role == Role::Director && start.parent_id.is_none()).then_some(&start.id);
            let mut stack = vec![(start, 0)];
            while let Some((row, level)) = stack.pop() {
                if visited.insert(&row.id) {
                    out.push(ChatRow { row, root, level });
                    stack.extend(
                        children
                            .get(&Some(&row.id))
                            .into_iter()
                            .flatten()
                            .rev()
                            .map(|r| (*r, level + 1)),
                    );
                }
            }
        }
        out
    }
}

fn director_root_in<'a>(
    by_id: &HashMap<&AgentId, &'a AgentRow>,
    id: &AgentId,
) -> Option<&'a AgentRow> {
    let mut row = by_id.get(id).copied();
    // Bound the walk when handed a snapshot with cyclic parent pointers.
    for _ in 0..by_id.len() {
        let agent = row?;
        if agent.role == Role::Director && agent.parent_id.is_none() {
            return Some(agent);
        }
        row = agent
            .parent_id
            .as_ref()
            .and_then(|parent| by_id.get(parent).copied());
    }
    None
}

/// The agent is launching or mid-turn: the footer spinner animates for it.
pub(super) fn working(row: &AgentRow) -> bool {
    match row.lifecycle {
        Lifecycle::Starting => true,
        Lifecycle::Running => row.status == RunStatus::Starting || row.status.is_working(),
        _ => false,
    }
}

#[cfg(test)]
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
    resume_order(rows).map(|row| row.id.clone()).collect()
}

pub(super) fn resume_order<'a>(
    rows: impl IntoIterator<Item = &'a AgentRow>,
) -> impl Iterator<Item = &'a AgentRow> {
    let mut rows: Vec<_> = rows
        .into_iter()
        .filter(|r| r.lifecycle.eligible_for_bulk_resume())
        .collect();
    rows.sort_by_key(|r| {
        (
            r.role != Role::Director,
            std::cmp::Reverse(r.last_activity.as_ref().map(|a| a.at)),
        )
    });
    rows.into_iter()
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
