use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, Role};
use demi_protocol::artifact::{ArtifactListResult, ArtifactReceipt, ArtifactStatus};
use demi_protocol::forest::Registration;
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};

use super::{
    App, Focus, Link, NO_AGENT_SELECTED, board::safe_inline, message::Severity, scroll_into_view,
    tree::row_forest,
};
use crate::worker::Work;

#[derive(PartialEq, Eq)]
struct ArtifactScope {
    root: AgentId,
    parents: HashMap<AgentId, Option<AgentId>>,
}

impl ArtifactScope {
    fn from_rows(root: &AgentId, rows: &[AgentRow]) -> Option<Self> {
        let forest = row_forest(rows);
        let selected = &rows[forest.lookup(root).unique()?];
        let mut scope = Self {
            root: root.clone(),
            parents: HashMap::from([(root.clone(), selected.parent_id.clone())]),
        };
        // A uniquely registered selection always identifies its own receipts.
        // To include others, verify its lineage without the chat chooser's
        // visual fallback for malformed or orphaned rows.
        let verified = forest
            .lineage(root)
            .map_while(Registration::unique)
            .map(|index| &rows[index])
            .find(|row| row.parent_id.is_none() || row.role == Role::Director)
            .is_some_and(|row| row.parent_id.is_none());
        if !verified {
            return Some(scope);
        }
        let mut pending = vec![selected];
        // With unique rows and verified lineage, a descendant cannot reach
        // the selected row by two paths or join a cycle.
        while let Some(row) = pending.pop() {
            scope.parents.insert(row.id.clone(), row.parent_id.clone());
            pending.extend(
                forest
                    .children(&row.id)
                    .map(|index| &rows[index])
                    .filter(|child| {
                        child.role != Role::Director && forest.lookup(&child.id).unique().is_some()
                    }),
            );
        }
        Some(scope)
    }
}

#[derive(Default)]
pub(super) struct Artifacts {
    scope: Option<ArtifactScope>,
    generation: u64,
    due: bool,
    result: Option<Result<ArtifactListResult, String>>,
    index: usize,
    scroll: usize,
}

impl Artifacts {
    fn refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.due = true;
        self.result = None;
        self.index = 0;
        self.scroll = 0;
    }

    pub(super) fn take_due(&mut self) -> Option<Work> {
        if !std::mem::take(&mut self.due) {
            return None;
        }
        self.scope
            .as_ref()
            .map(|_| Work::ArtifactsList(self.generation))
    }

    pub(super) fn complete(&mut self, generation: u64, result: Result<ArtifactListResult, String>) {
        if generation == self.generation
            && let Some(scope) = &self.scope
        {
            self.result = Some(result.map(|mut result| {
                result
                    .receipts
                    .retain(|receipt| scope.parents.contains_key(&receipt.creator));
                result.catalog_url = None;
                result
            }));
        }
    }

    fn receipts(&self) -> &[ArtifactReceipt] {
        match &self.result {
            Some(Ok(result)) if result.status != ArtifactStatus::Off => &result.receipts,
            _ => &[],
        }
    }

    fn selected_url(&self) -> Option<&str> {
        if matches!(&self.result, Some(Ok(r)) if r.status == ArtifactStatus::Ready) {
            self.receipts().get(self.index)?.url.as_deref()
        } else {
            None
        }
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        self.index = self
            .index
            .saturating_add_signed(delta)
            .min(self.receipts().len().saturating_sub(1));
    }

    fn summary(&self) -> Line<'static> {
        let text = match &self.result {
            None => "Loading artifacts…".into(),
            Some(Err(error)) => format!("Could not list artifacts: {}", safe_inline(error)),
            Some(Ok(result)) => match result.status {
                ArtifactStatus::Off => "Artifact hosting is off".into(),
                ArtifactStatus::Unavailable => "Artifact hosting is unavailable".into(),
                ArtifactStatus::Ready if result.receipts.is_empty() => {
                    "No published artifacts in this subtree".into()
                }
                ArtifactStatus::Ready => format!(
                    "{}/{} · {}",
                    self.index + 1,
                    result.receipts.len(),
                    self.selected_url()
                        .map_or_else(|| "No URL available".into(), safe_inline),
                ),
            },
        };
        Line::styled(text, theme::MUTED)
    }
}

impl App {
    fn artifact_tree_current(&self) -> bool {
        self.authoritative_snapshot_received
            && self.link.state == Link::Up
            && self.link.connected
            && !self.link.lists_due
            && !self.link.snapshot_inflight
    }

    fn artifact_scope(&self) -> Option<ArtifactScope> {
        ArtifactScope::from_rows(self.selected.as_ref()?, &self.agents)
    }

    pub(super) fn check_artifacts_topology(&mut self) {
        if self.focus == Focus::Artifacts && self.artifacts.scope != self.artifact_scope() {
            self.invalidate_artifacts();
        }
    }

    pub(super) fn check_artifacts_target(&mut self) -> bool {
        if self.focus != Focus::Artifacts {
            return false;
        }
        if !self.artifact_tree_current()
            || !self
                .artifacts
                .scope
                .as_ref()
                .is_some_and(|scope| self.selected.as_ref() == Some(&scope.root))
        {
            self.invalidate_artifacts();
            return false;
        }
        true
    }

    pub(super) fn invalidate_artifacts(&mut self) {
        if self.focus == Focus::Artifacts {
            self.close_artifacts();
            self.notice(
                Severity::Warning,
                "Artifact scope changed; reopen with Space a",
            );
        }
    }

    pub(super) fn open_artifacts(&mut self) {
        let selected = self.selected.clone();
        if !self.drain_feed() || !self.artifact_tree_current() || self.selected != selected {
            self.notice(Severity::Warning, "Artifact tree is not current; try again");
            return;
        }
        if self.selected.is_none() {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        }
        let Some(scope) = self.artifact_scope() else {
            self.notice(
                Severity::Warning,
                "Could not verify the selected artifact subtree",
            );
            return;
        };
        self.transcript_drag = None;
        self.dismiss_pickers();
        self.artifacts.scope = Some(scope);
        self.artifacts.refresh();
        self.focus = Focus::Artifacts;
        self.dirty = true;
    }

    pub(super) fn close_artifacts(&mut self) {
        self.artifacts.scope = None;
        self.artifacts.due = false;
        self.artifacts.result = None;
        self.focus = Focus::Transcript;
        self.dirty = true;
    }

    pub(super) fn artifacts_key(&mut self, key: KeyEvent) {
        // A push can arrive while the terminal waits for this key. Apply it
        // before refreshing or copying, without routing the same key to chat
        // if the update closes the picker.
        self.drain_feed();
        if !self.check_artifacts_target() {
            return;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => self.close_artifacts(),
            (KeyCode::Char('r'), KeyModifiers::CONTROL) if key.kind == KeyEventKind::Press => {
                self.artifacts.refresh();
            }
            (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
                self.artifacts.move_selection(-1)
            }
            (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
                self.artifacts.move_selection(1)
            }
            (KeyCode::Enter | KeyCode::Char('y'), KeyModifiers::NONE)
                if key.kind == KeyEventKind::Press =>
            {
                if let Some(url) = self.artifacts.selected_url() {
                    self.yank(url.to_owned());
                } else {
                    self.notice(Severity::Warning, "No artifact URL to copy");
                }
            }
            _ => return,
        }
        self.dirty = true;
    }

    pub(super) fn draw_artifacts(&mut self, frame: &mut ratatui::Frame<'_>, body: Rect) {
        let name = self
            .artifacts
            .scope
            .as_ref()
            .map(|scope| self.agent_name(&scope.root))
            .unwrap_or_default();
        let block = Block::bordered().title(format!(" Artifacts · {} ", safe_inline(&name)));
        let inner = block.inner(body);
        frame.render_widget(block, body);
        if inner.is_empty() {
            return;
        }
        let summary = Rect::new(inner.x, inner.y, inner.width, 1);
        frame.render_widget(Paragraph::new(self.artifacts.summary()), summary);
        if inner.height < 2 {
            return;
        }
        let hints = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::styled(
                "Enter copy URL · Ctrl+r refresh · Esc close",
                theme::MUTED,
            )),
            hints,
        );
        let rows = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 2);
        self.hit_rects.artifact_rows = rows;
        let state = &mut self.artifacts;
        scroll_into_view(&mut state.scroll, state.index, usize::from(rows.height));
        let state = &self.artifacts;
        let lines: Vec<_> = state
            .receipts()
            .iter()
            .enumerate()
            .skip(state.scroll)
            .take(usize::from(rows.height))
            .map(|(index, receipt)| {
                let selected = state.index == index;
                let marker = if selected { ">" } else { " " };
                let text = format!(
                    "{marker} {} · {}  [{}]",
                    safe_inline(&self.agent_name(&receipt.creator)),
                    safe_inline(&receipt.title),
                    safe_inline(&receipt.key)
                );
                if selected {
                    Line::styled(text, theme::ACCENT)
                } else {
                    Line::raw(text)
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::row;

    #[test]
    fn artifact_scope_never_crosses_ambiguous_or_malformed_edges() {
        let agent = |id, parent: Option<&str>, role| {
            let mut row = row(id);
            row.role = role;
            row.parent_id = parent.map(Into::into);
            row
        };
        let (d, w) = (Role::Director, Role::Worker);
        let rows = [
            agent("root", None, d),
            agent("child", Some("root"), w),
            agent("duplicate", Some("root"), w),
            agent("duplicate", Some("child"), w),
            agent("below-duplicate", Some("duplicate"), w),
            agent("nested-director", Some("child"), d),
            agent("below-director", Some("nested-director"), w),
            agent("orphan", Some("missing"), w),
            agent("below-orphan", Some("orphan"), w),
            agent("cycle", Some("cycle"), w),
            agent("below-cycle", Some("cycle"), w),
        ];

        let scope = ArtifactScope::from_rows(&"root".into(), &rows).unwrap();
        assert_eq!(
            scope.parents,
            HashMap::from([("root".into(), None), ("child".into(), Some("root".into()))])
        );
        for selected in ["below-duplicate", "nested-director", "orphan", "cycle"] {
            let selected = AgentId::from(selected);
            let scope = ArtifactScope::from_rows(&selected, &rows).unwrap();
            assert_eq!(scope.parents.len(), 1);
            assert!(scope.parents.contains_key(&selected));
        }
        for missing in ["duplicate", "missing"] {
            assert!(ArtifactScope::from_rows(&missing.into(), &rows).is_none());
        }
    }
}
