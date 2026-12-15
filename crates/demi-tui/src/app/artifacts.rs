use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, Role};
use demi_protocol::artifact::{ArtifactListResult, ArtifactReceipt, ArtifactStatus};
use demi_protocol::forest::Registration;
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::{
    App, Focus, Link, board::safe_inline, feedback_layout::form_issue, message::Severity,
    scroll_into_view, surface, tree::row_forest,
};
use crate::worker::Work;

#[derive(PartialEq, Eq)]
struct ArtifactScope {
    root: AgentId,
    parents: HashMap<AgentId, Option<AgentId>>,
    verified_subtree: bool,
}

impl ArtifactScope {
    fn from_rows(root: &AgentId, rows: &[AgentRow]) -> Option<Self> {
        let forest = row_forest(rows);
        let selected = &rows[forest.lookup(root).unique()?];
        let mut scope = Self {
            root: root.clone(),
            parents: HashMap::from([(root.clone(), selected.parent_id.clone())]),
            verified_subtree: false,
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
        scope.verified_subtree = true;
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
    /// Native project reads may target a lead without changing the chat.
    origin: Option<AgentId>,
    return_focus: Option<Focus>,
    generation: u64,
    due: bool,
    result: Option<Result<ArtifactListResult, String>>,
    index: usize,
    scroll: usize,
    wheel_unpainted: bool,
}

impl Artifacts {
    fn refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.due = true;
        self.result = None;
        self.index = 0;
        self.scroll = 0;
        self.wheel_unpainted = false;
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
            Some(Ok(result)) if result.status == ArtifactStatus::Ready => &result.receipts,
            _ => &[],
        }
    }

    fn selected_receipt(&self) -> Option<&ArtifactReceipt> {
        self.receipts().get(self.index)
    }

    fn selected_url(&self) -> Option<&str> {
        if matches!(&self.result, Some(Ok(r)) if r.status == ArtifactStatus::Ready) {
            self.receipts().get(self.index)?.url.as_deref()
        } else {
            None
        }
    }

    pub(super) fn wheel(&mut self, delta: isize) {
        let previous = self.index;
        self.move_selection(delta.signum());
        self.wheel_unpainted |= self.index != previous;
    }

    fn move_selection(&mut self, delta: isize) {
        self.index = self
            .index
            .saturating_add_signed(delta)
            .min(self.receipts().len().saturating_sub(1));
    }

    fn summary(&self) -> Line<'static> {
        let text = match &self.result {
            None => "Loading artifacts…".into(),
            Some(Err(error)) => {
                return form_issue(
                    Severity::Error,
                    &format!("Could not list artifacts: {error}"),
                );
            }
            Some(Ok(result)) => match result.status {
                ArtifactStatus::Off => "Artifact hosting is off".into(),
                ArtifactStatus::Unavailable => {
                    return form_issue(Severity::Warning, "Artifact hosting is unavailable");
                }
                ArtifactStatus::Ready if result.receipts.is_empty() => {
                    "No published artifacts in this subtree".into()
                }
                ArtifactStatus::Ready => format!(
                    "{}/{} · {}",
                    self.index + 1,
                    result.receipts.len(),
                    self.selected_url()
                        .map_or("No URL", |_| "URL ready · Enter/y copies"),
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

    fn artifact_scope(&self, root: &AgentId) -> Option<ArtifactScope> {
        ArtifactScope::from_rows(root, &self.agents)
    }

    pub(super) fn check_artifacts_topology(&mut self) {
        if self.focus != Focus::Artifacts {
            return;
        }
        let current = self
            .artifacts
            .scope
            .as_ref()
            .and_then(|scope| self.artifact_scope(&scope.root));
        if self.artifacts.scope != current {
            self.invalidate_artifacts();
        }
    }

    pub(super) fn check_artifacts_target(&mut self) -> bool {
        if self.focus != Focus::Artifacts {
            return false;
        }
        if !self.artifact_tree_current() {
            self.close_artifacts();
            self.notice(
                Severity::Warning,
                "Artifact snapshot is offline or stale; reconnect and reopen with Space p a",
            );
            return false;
        }
        if self.artifacts.scope.is_none() || self.artifacts.origin != self.selected {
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
                "Artifact scope changed; reopen the exact scope with Space p a",
            );
        }
    }

    #[cfg(test)]
    pub(super) fn open_artifacts(&mut self) {
        if let Some(root) = self.selected.clone() {
            self.open_project_artifacts(&root);
        }
    }

    pub(super) fn open_project_artifacts(&mut self, root: &AgentId) -> bool {
        let before = self.leader_anchor();
        if !self.drain_feed() || !self.artifact_tree_current() || self.leader_anchor() != before {
            self.notice(Severity::Warning, "Artifact tree is not current; try again");
            return false;
        }
        let Some(scope) = self.artifact_scope(root) else {
            self.notice(
                Severity::Warning,
                "Could not verify the exact project artifact scope",
            );
            return false;
        };
        let return_focus = self.focus;
        self.transcript_drag = None;
        self.dismiss_pickers();
        self.artifacts.scope = Some(scope);
        self.artifacts.origin = self.selected.clone();
        self.artifacts.return_focus = Some(return_focus);
        self.artifacts.refresh();
        self.focus = Focus::Artifacts;
        self.dirty = true;
        true
    }

    pub(super) fn close_artifacts(&mut self) {
        self.artifacts.scope = None;
        self.artifacts.origin = None;
        self.artifacts.due = false;
        self.artifacts.result = None;
        self.focus = self
            .artifacts
            .return_focus
            .take()
            .unwrap_or(Focus::Transcript);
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
                if key.kind == KeyEventKind::Press && !self.artifacts.wheel_unpainted =>
            {
                if let Some(url) = self.artifacts.selected_url().map(str::to_owned) {
                    match self.clipboard.set_text(url) {
                        Ok(()) => self.notice(Severity::Info, "Artifact URL sent to clipboard"),
                        Err(error) => {
                            self.notice(Severity::Error, super::clipboard_unavailable(error))
                        }
                    }
                } else {
                    self.notice(Severity::Warning, "No artifact URL to copy");
                }
            }
            _ => return,
        }
        self.dirty = true;
    }

    pub(super) fn draw_artifacts(&mut self, frame: &mut ratatui::Frame<'_>, body: Rect) {
        let scope = self.artifacts.scope.as_ref();

        if body.is_empty() {
            return;
        }
        let title = scope.map_or_else(
            || "Artifacts".to_owned(),
            |scope| {
                let label =
                    self.agent_label(&scope.root, usize::from(body.width).saturating_sub(12));
                format!("Artifacts · {label}")
            },
        );
        frame.render_widget(
            Paragraph::new(Line::styled(title, theme::ACCENT)),
            Rect::new(body.x, body.y, body.width, 1),
        );
        if body.height < 2 {
            return;
        }
        frame.render_widget(
            Paragraph::new(Line::styled(
                "─".repeat(usize::from(body.width)),
                theme::MUTED,
            )),
            Rect::new(body.x, body.y + 1, body.width, 1),
        );
        if body.height < 3 {
            return;
        }

        let mut content = Rect::new(
            body.x,
            body.y + 2,
            body.width,
            body.height.saturating_sub(2),
        );
        let footer_rows = usize::from(content.height > 1);
        let footer_y = content.bottom().saturating_sub(footer_rows as u16);
        let offline = !self.artifact_tree_current();
        let status = if offline {
            Line::styled("Offline · cached links cannot be copied", theme::MUTED)
        } else {
            self.artifacts.summary()
        };
        frame.render_widget(
            Paragraph::new(status),
            Rect::new(content.x, content.y, content.width, 1),
        );
        content.y = content.y.saturating_add(1);
        content.height = content.height.saturating_sub(1 + footer_rows as u16);
        let content_bottom = footer_y;

        let scope_lines = scope.map(|scope| {
            let branch = if scope.verified_subtree {
                format!(
                    "subtree · {} agent{}",
                    scope.parents.len(),
                    if scope.parents.len() == 1 { "" } else { "s" }
                )
            } else {
                "selected only".to_owned()
            };
            let name_budget = usize::from(content.width)
                .saturating_sub("Scope: ".len() + " · ".len() + branch.len());
            vec![
                Line::styled(
                    format!(
                        "Scope: {} · {branch}",
                        self.agent_label(&scope.root, name_budget)
                    ),
                    theme::MUTED,
                ),
                Line::styled(
                    format!("Root ID: {}", safe_inline(&scope.root.0)),
                    theme::MUTED,
                ),
            ]
        });
        if let Some(lines) = scope_lines
            && usize::from(content_bottom.saturating_sub(content.y)) > lines.len() + 1
        {
            for line in lines {
                frame.render_widget(
                    Paragraph::new(line),
                    Rect::new(content.x, content.y, content.width, 1),
                );
                content.y = content.y.saturating_add(1);
            }
        }

        let details = self.artifacts.selected_receipt().map(|receipt| {
            vec![
                Line::styled(
                    format!("Selected · {}", safe_inline(&receipt.title)),
                    theme::ACCENT,
                ),
                surface::field(
                    "Creator",
                    &self.agent_label(
                        &receipt.creator,
                        usize::from(content.width).saturating_sub("Creator: ".len()),
                    ),
                ),
                surface::field(
                    "Creator ID",
                    &clip_artifact_text(
                        &safe_inline(&receipt.creator.0),
                        usize::from(content.width).saturating_sub("Creator ID: ".len()),
                    ),
                ),
                surface::field(
                    "Key",
                    &clip_artifact_text(
                        &safe_inline(&receipt.key),
                        usize::from(content.width).saturating_sub("Key: ".len()),
                    ),
                ),
                surface::field(
                    "Revision time (Unix ms)",
                    &receipt.updated_at_ms.to_string(),
                ),
            ]
        });
        // Keep at least one publication row. On a short terminal, scope and list
        // outrank these optional details; enlarge the pane to inspect the revision.
        if let Some(details) = details
            && body.height >= 20
            && usize::from(content_bottom.saturating_sub(content.y))
                >= details.len() + self.artifacts.receipts().len().clamp(1, 3)
        {
            for line in details {
                frame.render_widget(
                    Paragraph::new(line),
                    Rect::new(content.x, content.y, content.width, 1),
                );
                content.y = content.y.saturating_add(1);
            }
        }

        if footer_rows > 0 {
            let hint = artifact_hint(
                usize::from(body.width),
                self.artifacts.selected_url().is_some() && !offline,
                !self.artifacts.receipts().is_empty(),
            );
            frame.render_widget(
                Paragraph::new(Line::styled(hint, theme::MUTED)),
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
            );
        }
        let rows = Rect::new(
            content.x,
            content.y,
            content.width,
            content_bottom.saturating_sub(content.y),
        );
        self.hit_rects.artifact_rows = rows;
        let state = &mut self.artifacts;
        scroll_into_view(&mut state.scroll, state.index, usize::from(rows.height));
        if !rows.is_empty() && state.selected_receipt().is_some() {
            state.wheel_unpainted = false;
        }
        let state = &self.artifacts;
        let creator_width = usize::from(rows.width)
            .min(12)
            .min(usize::from(rows.width) / 4);
        let key_width = usize::from(rows.width)
            .min(10)
            .min(usize::from(rows.width) / 4);
        let title_width = usize::from(rows.width).saturating_sub(creator_width + key_width + 6);
        let lines: Vec<_> = state
            .receipts()
            .iter()
            .enumerate()
            .skip(state.scroll)
            .take(usize::from(rows.height))
            .map(|(index, receipt)| {
                let selected = state.index == index;
                let marker = if selected { ">" } else { " " };
                let creator = self.agent_label(&receipt.creator, creator_width);
                let title = clip_artifact_text(&safe_inline(&receipt.title), title_width);
                let key =
                    clip_artifact_text(&safe_inline(&receipt.key), key_width.saturating_sub(2));
                let text = format!("{marker} {creator} · {title}  [{key}]");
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

fn clip_artifact_text(text: &str, width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    if width == 0 {
        return String::new();
    }
    let mut output = String::new();
    let mut used = 0;
    let mut shortened = false;
    for grapheme in text.graphemes(true) {
        let grapheme_width = UnicodeWidthStr::width(grapheme);
        if used + grapheme_width > width {
            shortened = true;
            break;
        }
        output.push_str(grapheme);
        used += grapheme_width;
    }
    if shortened {
        while used + 1 > width {
            let Some(last) = output.graphemes(true).next_back() else {
                break;
            };
            used -= UnicodeWidthStr::width(last);
            output.truncate(output.len() - last.len());
        }
        output.push('…');
    }
    output
}

fn artifact_hint(width: usize, copyable: bool, has_rows: bool) -> &'static str {
    if width >= 54 {
        if copyable {
            "Enter/y copy URL · Ctrl+r refresh · Esc close"
        } else if has_rows {
            "↑/↓ select · Ctrl+r refresh · Esc close"
        } else {
            "Ctrl+r refresh · Esc close"
        }
    } else if copyable {
        "↵/y copy URL ^R refresh Esc close"
    } else if has_rows {
        "↑↓ select ^R refresh Esc close"
    } else {
        "^R refresh Esc close"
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

    #[test]
    fn project_scope_opens_from_general_and_returns_without_retargeting() {
        use crossterm::event::MouseEventKind;
        use ratatui::{Terminal, backend::TestBackend};
        use std::{cell::RefCell, rc::Rc};

        #[derive(Clone, Default)]
        struct Clipboard(Rc<RefCell<Vec<String>>>);
        impl crate::clipboard::TextClipboard for Clipboard {
            fn set_text(&mut self, text: String) -> Result<(), String> {
                self.0.borrow_mut().push(text);
                Ok(())
            }
        }

        let mut app = crate::app::test_support::app();
        app.authoritative_snapshot_received = true;
        app.link.state = Link::Up;
        app.focus = super::super::Focus::Projects;
        let project = AgentId::from("project-lead");
        app.agents.push(row("project-lead"));
        let clipboard = Clipboard::default();
        app.clipboard = Box::new(clipboard.clone());

        assert!(app.open_project_artifacts(&project));
        assert_eq!(app.selected, Some(AgentId::from("agent-a")));
        assert_eq!(
            app.artifacts.scope.as_ref().map(|scope| &scope.root),
            Some(&project)
        );
        let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
            panic!("project scope opens one read-only owner-list request");
        };
        let receipt = |creator: &str, key: &str, url: &str| ArtifactReceipt {
            creator: AgentId::from(creator),
            key: key.into(),
            title: "CSV preview".into(),
            entry: "index.html".into(),
            updated_at_ms: 1_700_000_000_123,
            url: Some(url.into()),
        };
        app.artifacts.complete(
            generation,
            Ok(ArtifactListResult {
                status: ArtifactStatus::Ready,
                catalog_url: None,
                receipts: vec![
                    receipt("agent-a", "other", "http://wrong.invalid/"),
                    receipt("project-lead", "first", "http://owner.invalid/first/"),
                    receipt("project-lead", "review", "http://owner.invalid/review/"),
                    receipt("project-lead", "third", "http://owner.invalid/third/"),
                ],
            }),
        );
        assert_eq!(app.artifacts.receipts().len(), 3);
        let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
        terminal
            .draw(|frame| app.draw_artifacts(frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let display = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "Artifacts · project-lead",
            "Root ID: project-lead",
            "Creator ID: project-lead",
            "Revision time (Unix ms): 1700000000123",
        ] {
            assert!(display.contains(expected), "{expected}: {display}");
        }
        let creator_row = (0..buffer.area.height)
            .find(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, *y)].symbol())
                    .collect::<String>()
                    .starts_with("Creator:")
            })
            .expect("creator field is painted");
        assert_eq!(buffer[(0, creator_row)].fg, theme::ACCENT_COLOR);
        assert!(
            buffer[(0, creator_row)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        assert!(
            !display.contains("┌") && !display.contains("╭"),
            "{display}"
        );

        for (width, height) in [(40, 22), (40, 40), (80, 24), (120, 24)] {
            let mut resized = Terminal::new(TestBackend::new(width, height)).unwrap();
            resized
                .draw(|frame| app.draw_artifacts(frame, frame.area()))
                .unwrap();
            let buffer = resized.backend().buffer();
            let display = buffer
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                display.contains("Creator ID: project-lead"),
                "{width}x{height}: {display}"
            );
            assert!(
                display.contains("Revision time (Unix ms): 1700000000123"),
                "{width}x{height}: {display}"
            );
            let row = (0..buffer.area.height)
                .find(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, *y)].symbol())
                        .collect::<String>()
                        .starts_with("Creator:")
                })
                .expect("creator field is painted at each supported width");
            assert_eq!(buffer[(0, row)].fg, theme::ACCENT_COLOR, "{width}x{height}");
            assert!(
                buffer[(0, row)]
                    .modifier
                    .contains(ratatui::style::Modifier::BOLD)
            );
        }
        terminal
            .draw(|frame| app.draw_artifacts(frame, frame.area()))
            .unwrap();

        let list = app.hit_rects.artifact_rows;
        app.mouse(MouseEventKind::ScrollDown, list.x, list.y);
        assert_eq!(app.artifacts.index, 1, "one report steps one artifact");
        assert!(clipboard.0.borrow().is_empty());
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        app.artifacts_key(enter);
        assert!(clipboard.0.borrow().is_empty(), "not yet painted");
        terminal
            .draw(|frame| app.draw_artifacts(frame, frame.area()))
            .unwrap();
        assert_eq!(app.artifacts.scroll, 0, "all artifacts fit");
        app.artifacts_key(enter);
        assert_eq!(
            &*clipboard.0.borrow(),
            &["http://owner.invalid/review/".to_owned()]
        );
        assert_eq!(app.selected, Some(AgentId::from("agent-a")));
        assert_eq!(app.notice_text(), "Artifact URL sent to clipboard");
        app.artifacts_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.focus, super::super::Focus::Projects);
    }

    #[test]
    fn artifact_list_errors_are_visible_as_typed_literal_diagnostics() {
        let state = Artifacts {
            result: Some(Err("fixture \u{1b}[31m".into())),
            ..Default::default()
        };
        let line = state.summary();
        assert_eq!(line.style, theme::ERROR);
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("Error: Could not list artifacts: fixture \\u{001b}[31m"));
        assert!(!text.chars().any(char::is_control));
    }

    #[test]
    fn unavailable_artifacts_are_not_presented_as_copyable_receipts() {
        use demi_protocol::artifact::{ArtifactListResult, ArtifactReceipt, ArtifactStatus};

        let mut state = Artifacts {
            scope: Some(ArtifactScope {
                root: AgentId::from("lead"),
                parents: HashMap::from([(AgentId::from("lead"), None)]),
                verified_subtree: false,
            }),
            ..Default::default()
        };
        state.complete(
            0,
            Ok(ArtifactListResult {
                status: ArtifactStatus::Unavailable,
                catalog_url: None,
                receipts: vec![ArtifactReceipt {
                    creator: AgentId::from("lead"),
                    key: "review".into(),
                    title: "stale".into(),
                    entry: "index.html".into(),
                    updated_at_ms: 1,
                    url: Some("http://old.invalid/".into()),
                }],
            }),
        );
        assert!(state.receipts().is_empty());
        assert!(state.selected_url().is_none());
        let summary = state.summary();
        assert!(
            summary.spans[0]
                .content
                .contains("Warning: Artifact hosting is unavailable")
        );
        assert_eq!(summary.style, theme::ATTENTION);
    }

    #[test]
    fn artifact_footer_stays_inside_phone_width_and_reports_copy_availability() {
        use unicode_width::UnicodeWidthStr;

        for width in [40, 54, 80, 120] {
            let hint = artifact_hint(width, true, true);
            assert!(UnicodeWidthStr::width(hint) <= width, "{width}: {hint}");
        }
        assert!(artifact_hint(40, true, true).contains("copy URL"));
        assert!(!artifact_hint(40, false, false).contains("copy URL"));
    }
}
