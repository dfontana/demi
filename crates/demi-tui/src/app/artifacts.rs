mod opener;

use std::collections::HashMap;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, Role};
use demi_protocol::artifact::{
    ArtifactListResult, ArtifactReceipt, ArtifactStatus, ArtifactUnpublishParams,
    ArtifactUnpublishResult, ArtifactUnpublishScope,
};
use demi_protocol::forest::Registration;
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::{
    App, ConfirmationKind, Focus, Link, OperationError, OperationResult,
    board::safe_inline,
    feedback_layout::form_issue,
    inbox::LEGACY_REVIEW_QUIET,
    message::{RecoveryOrigin, Severity},
    scroll_into_view, surface,
    tree::row_forest,
};
use crate::worker::Work;

#[derive(PartialEq, Eq)]
struct ArtifactScope {
    root: AgentId,
    parents: HashMap<AgentId, Option<AgentId>>,
    verified_subtree: bool,
    general: bool,
}

impl ArtifactScope {
    fn from_rows(root: &AgentId, rows: &[AgentRow]) -> Option<Self> {
        Self::build(root, rows, false)
    }

    fn build(root: &AgentId, rows: &[AgentRow], general: bool) -> Option<Self> {
        let forest = row_forest(rows);
        let selected = &rows[forest.lookup(root).unique()?];
        if general && (selected.role != Role::Director || selected.parent_id.is_some()) {
            return None;
        }
        let mut scope = Self {
            root: root.clone(),
            parents: HashMap::from([(root.clone(), selected.parent_id.clone())]),
            verified_subtree: false,
            general,
        };
        if general {
            return Some(scope);
        }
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

/// Immutable intent from one painted catalog receipt. Never include its URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnpublishPlan {
    pub params: ArtifactUnpublishParams,
    generation: u64,
    title: String,
    creator_name: String,
}

impl UnpublishPlan {
    pub(super) fn review_lines(&self, width: usize) -> Vec<Line<'static>> {
        let field = |label: &str, value: &str| {
            surface::field(
                label,
                &clip_artifact_text(&safe_inline(value), width.saturating_sub(label.len() + 2)),
            )
        };
        vec![
            surface::title("Unpublish artifact?", theme::ACCENT),
            field("Artifact", &self.title),
            field("Creator", &self.creator_name),
            surface::field("Creator ID", &self.params.creator.0),
            surface::field("Key", &self.params.key),
            surface::field("Edition", &self.params.publication.edition.to_string()),
            Line::styled(
                "Revokes the review link and deletes stored feedback.",
                surface::CONSEQUENCE,
            ),
            Line::raw("Does not retract input already sent to the creator."),
        ]
    }
}

#[derive(Default)]
pub(super) struct Artifacts {
    opener: opener::Opener,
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
    painted_selection: Option<(u64, usize)>,
    last_enter: Option<Instant>,
    pub(super) fence_enter_after_unpublish: bool,
}

impl Artifacts {
    pub(super) fn enter_held(&mut self, key: KeyEvent, now: Instant) -> bool {
        if key.code != KeyCode::Enter || !key.modifiers.is_empty() {
            return false;
        }
        if key.kind == KeyEventKind::Release {
            self.last_enter = None;
            self.fence_enter_after_unpublish = false;
            return false;
        }
        // Byte-only terminals send the same bytes for a held key. An Enter
        // used to choose a target or open a URL must not confirm removal.
        let recent = self
            .last_enter
            .replace(now)
            .is_some_and(|last| now.saturating_duration_since(last) < LEGACY_REVIEW_QUIET);
        let held = recent || key.kind == KeyEventKind::Repeat;
        if !held {
            self.fence_enter_after_unpublish = false;
        }
        held
    }
    pub(super) fn pasted(&mut self) {
        // Do not turn a trailing CR from a paste into an Open request.
        self.last_enter = Some(Instant::now());
    }

    pub(super) fn invalidate_paint(&mut self) {
        self.painted_selection = None;
    }

    fn refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.due = true;
        self.result = None;
        self.index = 0;
        self.scroll = 0;
        self.wheel_unpainted = false;
        self.painted_selection = None;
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
            self.painted_selection = None;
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
        let next = self
            .index
            .saturating_add_signed(delta)
            .min(self.receipts().len().saturating_sub(1));
        if next != self.index {
            self.index = next;
            self.painted_selection = None;
        }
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
                    if self.scope.as_ref().is_some_and(|scope| scope.general) {
                        "No published artifacts in General".into()
                    } else {
                        "No published artifacts in this subtree".into()
                    }
                }
                ArtifactStatus::Ready => format!(
                    "{}/{} · {}",
                    self.index + 1,
                    result.receipts.len(),
                    self.selected_url()
                        .map_or("No URL", |_| "URL ready · Enter opens on host"),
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

    fn artifact_scope(&self, root: &AgentId, general: bool) -> Option<ArtifactScope> {
        if general {
            ArtifactScope::build(root, &self.agents, true)
        } else {
            ArtifactScope::from_rows(root, &self.agents)
        }
    }

    fn unpublish_plan(&self) -> Option<UnpublishPlan> {
        let state = &self.artifacts;
        let scope = state.scope.as_ref()?;
        let receipt = state.selected_receipt()?;
        let publication = receipt.publication.clone()?;
        if !self.artifact_tree_current()
            || self.terminal_blurred
            || self.focus != Focus::Artifacts
            || state.origin != self.selected
            || state.painted_selection != Some((state.generation, state.index))
            || !scope.parents.contains_key(&receipt.creator)
            || publication.instance.is_empty()
            || publication.edition <= 0
            || state
                .receipts()
                .iter()
                .filter(|other| other.creator == receipt.creator && other.key == receipt.key)
                .count()
                != 1
        {
            return None;
        }
        let forest = row_forest(&self.agents);
        let mut lineage = Vec::new();
        for registration in forest.lineage(&receipt.creator) {
            let row = &self.agents[registration.unique()?];
            lineage.push(row.id.clone());
            if row.parent_id.is_none() {
                break;
            }
            if row.role == Role::Director {
                return None;
            }
        }
        let registry_scope = &self.agents[forest.lookup(&scope.root).unique()?];
        if !lineage.contains(&scope.root)
            || self.agents[forest.lookup(lineage.last()?).unique()?]
                .parent_id
                .is_some()
            || (registry_scope.role == Role::Director) != scope.general
        {
            return None;
        }
        Some(UnpublishPlan {
            params: ArtifactUnpublishParams {
                creator: receipt.creator.clone(),
                key: receipt.key.clone(),
                scope: scope.root.clone(),
                scope_kind: if scope.general {
                    ArtifactUnpublishScope::General
                } else {
                    ArtifactUnpublishScope::Subtree
                },
                lineage,
                publication,
            },
            generation: state.generation,
            title: receipt.title.clone(),
            creator_name: self.agent_name(&receipt.creator),
        })
    }

    pub(super) fn unpublish_current(&self, plan: &UnpublishPlan) -> bool {
        self.unpublish_plan().as_ref() == Some(plan)
    }

    pub(super) fn blur_artifacts(&mut self) {
        self.artifacts.invalidate_paint();
        if let Some(confirm) = &mut self.quit_confirmation
            && matches!(confirm.kind, ConfirmationKind::Artifact(_))
        {
            confirm.disarmed = Some(super::ReviewDisarmed::State);
            confirm.clear_hits();
        }
        if self
            .pending
            .take_if(|work| matches!(work, Work::ArtifactUnpublish(_)))
            .is_some()
        {
            self.clear_mutation_progress();
            self.notice(Severity::Warning, "Focus changed · Unpublish not attempted");
        }
    }

    pub(super) fn artifact_unpublished(
        &mut self,
        plan: UnpublishPlan,
        result: OperationResult<ArtifactUnpublishResult>,
    ) {
        use ArtifactUnpublishResult as Receipt;
        let scope_changed = matches!(result, Ok(Receipt::ScopeChanged));
        match result {
            Ok(Receipt::Removed) => self.notice(Severity::Info, "Artifact unpublished"),
            Ok(Receipt::Stale) => self.notice(
                Severity::Warning, "No unpublish: changed or gone", 
            ),
            Ok(Receipt::ScopeChanged) => self.notice(
                Severity::Warning, "No unpublish: scope changed. Reopen Artifacts.",
            ),
            Ok(Receipt::Unavailable) => self.notice(
                Severity::Warning, "No unpublish: unavailable",
            ),
            Err(OperationError::NotAttempted(error)) => self.notice(
                Severity::Warning, format!("Unpublish not attempted: {error}"),
            ),
            Err(OperationError::Refused(error)) => self.notice(
                Severity::Warning, format!("Unpublish refused: {error}"),
            ),
            Err(OperationError::Unconfirmed(error)) => self.recovery(
                RecoveryOrigin::Mutation("Unpublish artifact from", plan.params.creator.clone()),
                Severity::Error,
                "Unpublish not confirmed · check Artifacts",
                format!("Unpublish of key {} by {} was not confirmed: {error}. Check the exact publication before acting again. Demi did not retry.",
                    plan.params.key, plan.params.creator.0),
            ),
        }
        if self.focus == Focus::Artifacts && self.artifacts.generation == plan.generation {
            if scope_changed {
                self.close_artifacts();
            } else {
                // Refresh only the read; never replay a write or leave its old
                // selection available for a second Unpublish press.
                self.artifacts.refresh();
            }
        }
        self.dirty = true;
    }

    pub(super) fn check_artifacts_topology(&mut self) {
        if self.focus != Focus::Artifacts {
            return;
        }
        let current = self
            .artifacts
            .scope
            .as_ref()
            .and_then(|scope| self.artifact_scope(&scope.root, scope.general));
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
                "Artifact snapshot is offline or stale; reconnect and reopen Artifacts",
            );
            return false;
        }
        self.check_artifacts_topology();
        if self.focus != Focus::Artifacts {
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
                "Artifact scope changed; reopen the exact target in Artifacts",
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
        self.open_artifact_scope(root, false)
    }

    pub(super) fn open_general_artifacts(&mut self, director: &AgentId) -> bool {
        self.open_artifact_scope(director, true)
    }

    fn open_artifact_scope(&mut self, root: &AgentId, general: bool) -> bool {
        let before = self.leader_anchor();
        if !self.drain_feed() || !self.artifact_tree_current() || self.leader_anchor() != before {
            self.notice(Severity::Warning, "Artifact tree is not current; try again");
            return false;
        }
        let Some(scope) = self.artifact_scope(root, general) else {
            self.notice(
                Severity::Warning,
                if general {
                    "Could not verify General’s director"
                } else {
                    "Could not verify the exact project artifact scope"
                },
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
        self.artifacts.painted_selection = None;
        self.focus = self
            .artifacts
            .return_focus
            .take()
            .unwrap_or(Focus::Transcript);
        self.dirty = true;
    }

    pub(super) fn artifacts_key(&mut self, key: KeyEvent) {
        // A push can arrive while the terminal waits for this key. Apply it
        // before acting, without routing the same key to chat if the update
        // closes the picker.
        let caught_up = self.drain_feed();
        if !self.check_artifacts_target() {
            return;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                self.close_artifacts()
            }
            (KeyCode::Char('u'), KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                if self.mutation_pending() {
                    self.pending_submission_notice();
                } else if let Some(plan) = self.unpublish_plan() {
                    self.open_operation_review(ConfirmationKind::Artifact(Box::new(plan)));
                } else if self.artifacts.selected_receipt().is_some() {
                    self.notice(
                        Severity::Warning,
                        "Can't verify this publication for Unpublish",
                    );
                }
            }
            (KeyCode::Char('r'), KeyModifiers::CONTROL) if key.kind == KeyEventKind::Press => {
                self.artifacts.refresh();
            }
            (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
                self.artifacts.move_selection(-1)
            }
            (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
                self.artifacts.move_selection(1)
            }
            (KeyCode::Enter, KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                let state = &self.artifacts;
                match state.selected_url() {
                    None => self.notice(Severity::Warning, "No artifact URL to open"),
                    Some(url)
                        if caught_up
                            && !self.terminal_blurred
                            && state.painted_selection == Some((state.generation, state.index)) =>
                    {
                        self.open_artifact_url(url.to_owned());
                    }
                    Some(_) => return,
                }
            }
            (KeyCode::Char('y'), KeyModifiers::NONE)
                if key.kind == KeyEventKind::Press && !self.artifacts.wheel_unpainted =>
            {
                if let Some(url) = self.artifacts.selected_url().map(str::to_owned) {
                    self.copy_report(url, "Copied artifact URL".into());
                } else {
                    self.notice(Severity::Warning, "No artifact URL to copy");
                }
            }
            _ => return,
        }
        self.dirty = true;
    }

    pub(super) fn draw_artifacts(&mut self, frame: &mut ratatui::Frame<'_>, body: Rect) {
        // Even a draw too small for the list invalidates the previous paint.
        self.artifacts.invalidate_paint();
        let scope = self.artifacts.scope.as_ref();

        if body.is_empty() {
            return;
        }
        let title = scope.map_or_else(
            || "Artifacts".to_owned(),
            |scope| {
                if scope.general {
                    "General · Artifacts".into()
                } else {
                    let label =
                        self.agent_label(&scope.root, usize::from(body.width).saturating_sub(12));
                    format!("Artifacts · {label}")
                }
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
            Line::styled("Offline · cached links unavailable", theme::MUTED)
        } else if body.height < 5 && self.artifacts.selected_receipt().is_some() {
            Line::styled("Enlarge to show selected artifact", theme::MUTED)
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
            } else if scope.general {
                "director only".to_owned()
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
            let mut lines = vec![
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
            ];
            if let Some(publication) = receipt.publication.as_ref() {
                lines.push(surface::field("Edition", &publication.edition.to_string()));
            }
            lines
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
            state.painted_selection = Some((state.generation, state.index));
        }
        if footer_rows > 0 {
            let hint = artifact_hint(
                usize::from(body.width),
                self.artifacts.selected_url().is_some() && !offline && !rows.is_empty(),
                !self.artifacts.receipts().is_empty(),
                self.unpublish_plan().is_some() && !self.mutation_pending(),
            );
            frame.render_widget(
                Paragraph::new(Line::styled(hint, theme::MUTED)),
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
            );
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

fn artifact_hint(width: usize, copyable: bool, has_rows: bool, unpublish: bool) -> &'static str {
    match (width, copyable, unpublish) {
        (74.., true, true) => {
            "Enter open on host · y copy URL · u Unpublish · Ctrl+r refresh · Esc close"
        }
        (49.., true, true) => "↵ open · y copy · u Unpublish ^R refresh Esc back",
        (..=48, true, true) => "↵ open y copy u Unpublish ^R Esc back",
        (60.., true, false) => "Enter open on host · y copy URL · Ctrl+r refresh · Esc close",
        (_, true, false) => "↵ open y copy ^R refresh Esc close",
        (54.., false, true) => "u Unpublish · Ctrl+r refresh · Esc close",
        (_, false, true) => "u Unpublish ^R refresh Esc close",
        (54.., false, false) if has_rows => "↑/↓ select · Ctrl+r refresh · Esc close",
        (_, false, false) if has_rows => "↑↓ select ^R refresh Esc close",
        (54.., false, false) => "Ctrl+r refresh · Esc close",
        _ => "^R refresh Esc close",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::row;

    fn unpublish_fixture() -> App {
        use demi_protocol::artifact::ArtifactPublication;

        let mut app = crate::app::test_support::app();
        app.authoritative_snapshot_received = true;
        app.link.state = Link::Up;
        app.editor.set_text("an unsent draft");
        let scope = AgentId::from("agent-a");
        app.agents[1].parent_id = Some(scope.clone());
        app.agents[0].name = "same name".into();
        app.agents[1].name = "same name".into();
        assert!(app.open_project_artifacts(&scope));
        let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
            panic!()
        };
        app.artifacts.complete(
            generation,
            Ok(ArtifactListResult {
                status: ArtifactStatus::Ready,
                catalog_url: None,
                receipts: ["agent-a", "agent-b"]
                    .into_iter()
                    .map(|id| ArtifactReceipt {
                        creator: id.into(),
                        key: "long-key-identical-for-both-workers-and-longer-than-one-row".into(),
                        title: "Same title".into(),
                        entry: "index.html".into(),
                        updated_at_ms: 1,
                        url: None,
                        publication: Some(ArtifactPublication {
                            instance: format!("instance-{id}"),
                            edition: 2,
                        }),
                    })
                    .collect(),
            }),
        );
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn unpublish_reviews_only_a_painted_selection_and_fresh_enter() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = unpublish_fixture();
        let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        assert!(!app.artifact_review_open(), "unpainted result");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('u'));
        assert!(!app.artifact_review_open(), "unpainted movement");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        assert!(app.artifact_review_open());
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none(), "forwarded Enter before review paint");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert!(!app.quit_confirmation.as_ref().unwrap().accept.is_empty());
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        for text in [
            "Unpublish artifact?",
            "Creator ID: agent-b",
            "longer-than-one-row",
            "stored feedback",
            "already sent",
            "Enter unpublish",
        ] {
            assert!(rendered.contains(text), "{text}: {rendered}");
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none(), "legacy Enter still held");
        app.key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        assert!(app.pending.is_none(), "typed Enter repeat");
        app.key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        press(&mut app, KeyCode::Enter);
        let Some(Work::ArtifactUnpublish(plan)) = app.pending.take() else {
            panic!("fresh Enter must queue just this edition")
        };
        assert_eq!(plan.params.creator, "agent-b".into());
        assert_eq!(plan.params.scope, "agent-a".into());
        assert_eq!(plan.params.scope_kind, ArtifactUnpublishScope::Subtree);
        assert_eq!(
            plan.params.lineage,
            [AgentId::from("agent-b"), AgentId::from("agent-a")]
        );
        assert_eq!(plan.params.publication.instance, "instance-agent-b");
        assert_eq!(app.editor.text(), "an unsent draft");
        assert_eq!(app.selected, Some("agent-a".into()));
        assert!(app.allow_reviewed_dispatch(&Work::ArtifactUnpublish(plan.clone())));
        app.artifact_unpublished(
            *plan,
            Err(OperationError::Unconfirmed("lost response".into())),
        );
        assert!(app.notice_text().contains("not confirmed"));
        assert!(matches!(
            app.artifacts.take_due(),
            Some(Work::ArtifactsList(_))
        ));
        assert!(app.artifacts.take_due().is_none());
        assert!(app.pending.is_none(), "refresh does not replay");
    }

    #[test]
    fn unpublish_enter_tail_cannot_open_old_or_next_link() {
        use ratatui::{Terminal, backend::TestBackend};
        use std::{cell::RefCell, rc::Rc};

        struct Clipboard(Rc<RefCell<Vec<String>>>);
        impl crate::clipboard::TextClipboard for Clipboard {
            fn set_text(&mut self, text: String) -> Result<(), String> {
                self.0.borrow_mut().push(text);
                Ok(())
            }
        }

        let mut app = unpublish_fixture();
        let copied = Rc::new(RefCell::new(Vec::new()));
        app.clipboard = Some(Box::new(Clipboard(copied.clone())));
        let Some(Ok(list)) = &mut app.artifacts.result else {
            panic!("loaded shelf")
        };
        list.receipts[0].url = Some("http://fixture.invalid/old/".into());
        let mut next = list.clone();
        next.receipts.remove(0);
        next.receipts[0].url = Some("http://fixture.invalid/next/".into());
        let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);

        let Some(Work::ArtifactUnpublish(plan)) = app.pending.take() else {
            panic!("review accepted")
        };
        press(&mut app, KeyCode::Enter); // Raw CR repeat before the receipt.
        assert_ne!(app.notice_text(), "Opening on host…");
        assert!(copied.borrow().is_empty());

        app.artifact_unpublished(*plan, Ok(ArtifactUnpublishResult::Removed));
        let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
            panic!("refresh due")
        };
        app.artifacts.complete(generation, Ok(next));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter); // Raw CR repeat with another row painted.
        assert_ne!(app.notice_text(), "Opening on host…");
        assert!(copied.borrow().is_empty());

        app.key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.notice_text(), "Opening on host…");
        assert!(copied.borrow().is_empty());
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(&*copied.borrow(), &["http://fixture.invalid/next/"]);
    }

    #[test]
    fn unpublish_mouse_requires_matching_press_and_scope_at_dispatch() {
        use crossterm::event::{MouseButton, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = unpublish_fixture();
        let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let button = app.quit_confirmation.as_ref().unwrap().accept;
        app.mouse(MouseEventKind::Up(MouseButton::Left), button.x, button.y);
        assert!(app.pending.is_none(), "release is not a click");
        app.mouse(MouseEventKind::Down(MouseButton::Left), button.x, button.y);
        app.mouse(MouseEventKind::Drag(MouseButton::Left), button.x, button.y);
        app.mouse(MouseEventKind::Up(MouseButton::Left), button.x, button.y);
        assert!(
            app.pending.is_none(),
            "a drag within the action is not a click"
        );
        app.mouse(MouseEventKind::Down(MouseButton::Left), button.x, button.y);
        app.mouse(MouseEventKind::Up(MouseButton::Left), button.x, button.y);
        let work = app.pending.take().expect("click queues exact review");
        app.agents[0].parent_id = Some("now-missing".into());
        assert!(!app.allow_reviewed_dispatch(&work));
        assert!(app.notice_text().contains("not attempted"));
    }

    #[test]
    fn unpublish_disarms_between_pointer_events_on_lost_focus() {
        use crossterm::event::{MouseButton, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = unpublish_fixture();
        let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let button = app.quit_confirmation.as_ref().unwrap().accept;
        app.mouse(MouseEventKind::Down(MouseButton::Left), button.x, button.y);
        app.project_terminal_focus(false);
        app.project_terminal_focus(true);
        app.mouse(MouseEventKind::Up(MouseButton::Left), button.x, button.y);
        assert!(app.pending.is_none());
        assert!(app.quit_confirmation.as_ref().unwrap().disarmed.is_some());
        press(&mut app, KeyCode::Esc);
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.pending, Some(Work::ArtifactUnpublish(_))));
        app.project_terminal_focus(false);
        app.project_terminal_focus(true);
        assert!(app.pending.is_none(), "only undispatched work is canceled");
        assert!(app.notice_text().contains("not attempted"));
    }

    #[test]
    fn unverified_or_old_receipts_cannot_unpublish_and_scope_change_disarms() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = unpublish_fixture();
        let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        app.selected = Some("agent-b".into());
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none());
        assert!(app.quit_confirmation.as_ref().unwrap().disarmed.is_some());
        press(&mut app, KeyCode::Esc);

        let mut app = unpublish_fixture();
        let Some(Ok(list)) = &mut app.artifacts.result else {
            panic!()
        };
        list.receipts[0].publication = None;
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('u'));
        assert!(!app.artifact_review_open());
        assert!(app.notice_text().contains("verify"));
    }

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
        app.clipboard = Some(Box::new(clipboard.clone()));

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
            publication: Some(demi_protocol::artifact::ArtifactPublication {
                instance: format!("{creator}-{key}"),
                edition: 4,
            }),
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
            "Edition: 4",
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
        app.artifacts_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_ne!(app.notice_text(), "Opening on host…");
        let yank = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        app.artifacts_key(yank);
        assert!(clipboard.0.borrow().is_empty(), "not yet painted");
        terminal
            .draw(|frame| app.draw_artifacts(frame, frame.area()))
            .unwrap();
        assert_eq!(app.artifacts.scroll, 0, "all artifacts fit");
        app.artifacts_key(yank);
        assert_eq!(
            &*clipboard.0.borrow(),
            &["http://owner.invalid/review/".to_owned()]
        );
        assert_eq!(app.selected, Some(AgentId::from("agent-a")));
        assert_eq!(app.notice_text(), "Copied artifact URL");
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
                general: false,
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
                    publication: None,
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
    fn open_requires_fresh_enter_and_a_painted_url() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = unpublish_fixture();
        let Some(Ok(list)) = &mut app.artifacts.result else {
            panic!("loaded shelf")
        };
        list.receipts[1].url = Some("https://example.invalid/r/second/".into());
        let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.notice_text(), "No artifact URL to open");

        let release =
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
        app.key(release);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_ne!(app.notice_text(), "Opening on host…", "unpainted row");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        app.key(release);
        app.paste("ignore me\n");
        press(&mut app, KeyCode::Enter);
        assert_ne!(app.notice_text(), "Opening on host…", "trailing paste CR");
        app.key(release);
        let mut tiny = Terminal::new(TestBackend::new(40, 4)).unwrap();
        tiny.draw(|frame| app.draw_artifacts(frame, frame.area()))
            .unwrap();
        press(&mut app, KeyCode::Enter);
        assert_ne!(
            app.notice_text(),
            "Opening on host…",
            "no visible selection"
        );
        app.key(release);
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.notice_text(), "Opening on host…");
        app.notice(Severity::Info, "prior action finished");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.notice_text(), "prior action finished", "legacy repeat");
    }

    #[test]
    fn artifact_footer_fits_and_reports_only_available_actions() {
        use unicode_width::UnicodeWidthStr;

        for width in 40..=120 {
            for unpublish in [false, true] {
                for available in [false, true] {
                    let hint = artifact_hint(width, available, true, unpublish);
                    assert!(UnicodeWidthStr::width(hint) <= width, "{width}: {hint}");
                    assert_eq!(hint.contains("open"), available);
                    assert_eq!(hint.contains("y copy"), available);
                    assert_eq!(hint.contains("Unpublish"), unpublish);
                }
            }
        }
    }
}
