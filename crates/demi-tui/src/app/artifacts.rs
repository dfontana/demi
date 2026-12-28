use std::collections::HashMap;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, Role};
use demi_protocol::artifact::{
    ArtifactListResult, ArtifactReceipt, ArtifactRevisionParams, ArtifactRevisionResult,
    ArtifactStatus, ArtifactUnpublishParams, ArtifactUnpublishResult, ArtifactUnpublishScope,
};
use demi_protocol::authority::{AuthorityFence, ProjectAuthority, ProjectHandler};
use demi_protocol::forest::Registration;
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Paragraph};

use super::{
    App, ConfirmationKind, Focus, Link, OperationError, OperationResult,
    board::safe_inline,
    feedback_layout::form_issue,
    inbox::LEGACY_REVIEW_QUIET,
    message::{RecoveryOrigin, Severity},
    scroll_into_view, surface,
    tree::row_forest,
};
use crate::{
    editor::{Editor, draw_inline},
    worker::Work,
};

const REVISION_REQUEST_MAX_CHARS: usize = 4096;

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
pub(crate) struct ArtifactPlan {
    pub params: ArtifactUnpublishParams,
    generation: u64,
    title: String,
    creator_name: String,
}

impl ArtifactPlan {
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

#[derive(Clone)]
pub(crate) struct ArtifactRevisionPlan {
    pub(crate) artifact: ArtifactPlan,
    authority: Option<ProjectAuthority>,
    conversation_generation: u32,
}

impl ArtifactRevisionPlan {
    pub(crate) fn params(&self, request: String) -> ArtifactRevisionParams {
        ArtifactRevisionParams {
            target: self.artifact.params.clone(),
            request,
            authority: self.authority.as_ref().map(|a| AuthorityFence {
                lead_id: a.lead_id.clone(),
                revision: a.revision,
            }),
            conversation_generation: self.conversation_generation,
        }
    }
}

struct RevisionDraft {
    plan: ArtifactRevisionPlan,
    editor: Editor,
}

#[derive(Default)]
pub(super) struct Artifacts {
    pub(super) revision_available: bool,
    revision: Option<RevisionDraft>,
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
    pub(super) fence_enter_after_artifact_action: bool,
}

impl Artifacts {
    pub(super) fn enter_held(&mut self, key: KeyEvent, now: Instant) -> bool {
        if key.code != KeyCode::Enter || !key.modifiers.is_empty() {
            return false;
        }
        if key.kind == KeyEventKind::Release {
            self.last_enter = None;
            self.fence_enter_after_artifact_action = false;
            return false;
        }
        // Byte-only terminals send the same bytes for a held key. An Enter
        // used to choose a target (or copy a URL) must not confirm removal.
        let recent = self
            .last_enter
            .replace(now)
            .is_some_and(|last| now.saturating_duration_since(last) < LEGACY_REVIEW_QUIET);
        let held = recent || key.kind == KeyEventKind::Repeat;
        if !held {
            self.fence_enter_after_artifact_action = false;
        }
        held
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

    fn artifact_scope(&self, root: &AgentId, general: bool) -> Option<ArtifactScope> {
        if general {
            ArtifactScope::build(root, &self.agents, true)
        } else {
            ArtifactScope::from_rows(root, &self.agents)
        }
    }

    fn artifact_plan(&self) -> Option<ArtifactPlan> {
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
        Some(ArtifactPlan {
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

    pub(super) fn artifact_plan_current(&self, plan: &ArtifactPlan) -> bool {
        self.artifact_plan().as_ref() == Some(plan)
    }

    fn revision_plan(&self, artifact: ArtifactPlan) -> Option<ArtifactRevisionPlan> {
        let creator = &artifact.params.creator;
        if !self.artifacts.revision_available || !self.conversation_row_current(creator) {
            return None;
        }
        let authority = self.direct_current_send_authority(creator).ok()?;
        let conversation_generation = self.conversation_generation(creator);
        Some(ArtifactRevisionPlan {
            artifact,
            authority,
            conversation_generation,
        })
    }

    fn revision_recipient_current(&self, plan: &ArtifactRevisionPlan) -> bool {
        let creator = &plan.artifact.params.creator;
        self.artifacts.revision_available
            && self.conversation_row_current(creator)
            && self.conversation_generation(creator) == plan.conversation_generation
            && self.direct_current_send_authority(creator).as_ref() == Ok(&plan.authority)
    }

    pub(super) fn artifact_revision_plan_current(&self, plan: &ArtifactRevisionPlan) -> bool {
        self.artifact_plan_current(&plan.artifact) && self.revision_recipient_current(plan)
    }

    pub(super) fn artifact_revision_composing(&self) -> bool {
        self.focus == Focus::Artifacts && self.artifacts.revision.is_some()
    }

    pub(super) fn artifact_revision_paste(&mut self, text: &str) {
        if !self.drain_feed() || !self.check_artifacts_target() || self.terminal_blurred {
            return;
        }
        if let Some(draft) = &mut self.artifacts.revision {
            draft.editor.paste(text);
            self.dirty = true;
        }
    }

    pub(super) fn blur_artifacts(&mut self) {
        self.artifacts.invalidate_paint();
        if let Some(confirm) = &mut self.quit_confirmation
            && matches!(confirm.kind, ConfirmationKind::Artifact(_))
        {
            confirm.disarmed = Some(super::ReviewDisarmed::State);
            confirm.clear_hits();
        }
        if let Some(work) = self.pending.take_if(|work| {
            matches!(
                work,
                Work::ArtifactUnpublish(_) | Work::ArtifactRevision(..)
            )
        }) {
            self.clear_mutation_progress();
            let action = if matches!(work, Work::ArtifactRevision(..)) {
                "revision request"
            } else {
                "Unpublish"
            };
            self.notice(
                Severity::Warning,
                format!("Focus changed · {action} not attempted"),
            );
        }
    }

    pub(super) fn artifact_unpublished(
        &mut self,
        plan: ArtifactPlan,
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

    pub(super) fn artifact_revision_requested(
        &mut self,
        plan: ArtifactRevisionPlan,
        request: String,
        result: OperationResult<ArtifactRevisionResult>,
    ) {
        use ArtifactRevisionResult as Receipt;
        if matches!(result, Ok(Receipt::Held)) {
            // The daemon proved nothing was delivered. Recover the text only
            // in the original, still-visible catalog visit, never send it again.
            if self.drain_feed()
                && self.check_artifacts_target()
                && self.input_owner() == super::InputOwner::Pane
                && self.artifact_revision_plan_current(&plan)
            {
                self.artifacts.revision = Some(RevisionDraft {
                    plan,
                    editor: Editor::new(&request),
                });
                self.artifacts.invalidate_paint();
            }
            self.notice(Severity::Warning, "Revision held · not delivered");
            return;
        }
        match result {
            Ok(Receipt::Accepted) => self.notice(Severity::Info, "Revision request accepted"),
            Ok(Receipt::Held) => unreachable!("handled above"),
            Ok(Receipt::Stale) => self.notice(Severity::Warning, "Artifact changed · not sent"),
            Ok(Receipt::Unavailable) => self.notice(Severity::Warning, "Revision request unavailable"),
            Err(OperationError::NotAttempted(error)) => self.notice(
                Severity::Warning, format!("Revision request not attempted: {error}"),
            ),
            Err(OperationError::Refused(error)) => self.notice(
                Severity::Warning, format!("Revision request refused: {error}"),
            ),
            Ok(Receipt::Unconfirmed) | Err(OperationError::Unconfirmed(_)) => self.recovery(
                RecoveryOrigin::Mutation("revision request to", plan.artifact.params.creator.clone()),
                Severity::Error,
                "Request unconfirmed · check chat",
                format!("Check {}’s chat for the revision request for {} (edition {}) before trying again. Demi did not retry.",
                    plan.artifact.creator_name, plan.artifact.params.key, plan.artifact.params.publication.edition),
            ),
        }
        if self.focus == Focus::Artifacts && self.artifacts.generation == plan.artifact.generation {
            self.artifacts.refresh();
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
        if self.artifacts.scope != current
            || (self.artifacts.scope.is_some()
                && self
                    .artifacts
                    .revision
                    .as_ref()
                    .is_some_and(|draft| !self.revision_recipient_current(&draft.plan)))
        {
            self.invalidate_artifacts();
        }
    }

    pub(super) fn check_artifacts_target(&mut self) -> bool {
        if self.focus != Focus::Artifacts {
            return false;
        }
        if !self.artifact_tree_current() {
            if self.artifact_revision_composing() {
                self.invalidate_artifacts();
            } else {
                self.close_artifacts();
                self.notice(
                    Severity::Warning,
                    "Artifact snapshot is offline or stale; reconnect and reopen Artifacts",
                );
            }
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
        if self.artifact_revision_composing() {
            // Keep the old draft visible and disarmed until Esc. Retiring a
            // scope must never route the next keystroke to a chat draft.
            self.dirty |= self.artifacts.scope.take().is_some();
            self.artifacts.due = false;
            self.artifacts.result = None;
            self.artifacts.invalidate_paint();
            if self.artifacts.return_focus == Some(Focus::Input) {
                self.artifacts.return_focus = Some(Focus::Transcript);
            }
        } else if self.focus == Focus::Artifacts {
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
        self.artifacts.revision = None;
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

    pub(super) fn artifacts_key(&mut self, key: KeyEvent, held_enter: bool) {
        // A push can arrive while the terminal waits for this key. Apply it
        // before refreshing or copying, without routing the same key to chat
        // if the update closes the picker.
        let feed_current = self.drain_feed();
        let target_current = self.check_artifacts_target();
        if self.artifact_revision_composing() {
            self.artifact_revision_key(key, held_enter, feed_current && target_current);
            return;
        }
        if !target_current {
            return;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                self.close_artifacts()
            }
            (KeyCode::Char('u'), KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                if self.mutation_pending() {
                    self.pending_submission_notice();
                } else if let Some(plan) = self.artifact_plan() {
                    self.open_operation_review(ConfirmationKind::Artifact(Box::new(plan)));
                } else if self.artifacts.selected_receipt().is_some() {
                    self.notice(
                        Severity::Warning,
                        "Can't verify this publication for Unpublish",
                    );
                }
            }
            (KeyCode::Char('r'), KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                if self.mutation_pending() {
                    self.pending_submission_notice();
                } else if !self.artifacts.revision_available {
                    self.notice(Severity::Warning, "Revision requests unavailable");
                } else if let Some(plan) = self
                    .artifact_plan()
                    .filter(|_| feed_current)
                    .and_then(|artifact| self.revision_plan(artifact))
                {
                    self.artifacts.revision = Some(RevisionDraft {
                        plan,
                        editor: Editor::default(),
                    });
                    self.artifacts.invalidate_paint();
                    self.review_suffix_down = Some(key.code);
                } else if self.artifacts.selected_receipt().is_some() {
                    self.notice(Severity::Warning, "Can't verify revision target or handler");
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
            (KeyCode::Enter | KeyCode::Char('y'), KeyModifiers::NONE)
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

    fn artifact_revision_key(&mut self, key: KeyEvent, held_enter: bool, target_current: bool) {
        let draft = self
            .artifacts
            .revision
            .as_ref()
            .expect("revision composer open");
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) if key.kind == KeyEventKind::Press => {
                if self.artifacts.scope.is_none() {
                    self.close_artifacts();
                } else {
                    self.artifacts.revision = None;
                    self.artifacts.invalidate_paint();
                }
                self.review_suffix_down = Some(key.code);
            }
            (KeyCode::Enter, KeyModifiers::NONE)
                if key.kind == KeyEventKind::Press && !held_enter =>
            {
                if !target_current || !self.artifact_revision_plan_current(&draft.plan) {
                    self.notice(
                        Severity::Warning,
                        "Can't verify revision target · request not sent",
                    );
                    return;
                }
                let request = draft.editor.text();
                if request.trim().is_empty() {
                    self.notice(Severity::Warning, "Describe the changes before sending");
                    return;
                }
                if request.chars().count() > REVISION_REQUEST_MAX_CHARS {
                    self.notice(
                        Severity::Warning,
                        "Revision request exceeds 4096 characters",
                    );
                    return;
                }
                let plan = Box::new(draft.plan.clone());
                if self.queue(Work::ArtifactRevision(plan, request)) {
                    self.artifacts.revision = None;
                    self.artifacts.fence_enter_after_artifact_action = true;
                }
            }
            // The draft gets editor keys only: no chat, shortcuts, or picker motion.
            _ if key.code != KeyCode::Esc && target_current => {
                if let Some(draft) = &mut self.artifacts.revision {
                    draft.editor.handle_key(key);
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    pub(super) fn draw_artifacts(&mut self, frame: &mut ratatui::Frame<'_>, body: Rect) {
        if self.artifacts.revision.is_some() {
            self.draw_artifact_revision(frame, body);
            return;
        }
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
        state.painted_selection = None;
        if !rows.is_empty() && state.selected_receipt().is_some() {
            state.wheel_unpainted = false;
            state.painted_selection = Some((state.generation, state.index));
        }
        if footer_rows > 0 {
            let guarded = self.artifact_plan().filter(|_| !self.mutation_pending());
            let revision = guarded
                .as_ref()
                .is_some_and(|plan| self.revision_plan(plan.clone()).is_some());
            let hint = artifact_hint(
                usize::from(body.width),
                self.artifacts.selected_url().is_some() && !offline,
                !self.artifacts.receipts().is_empty(),
                guarded.is_some(),
                revision,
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

    fn draw_artifact_revision(&mut self, frame: &mut ratatui::Frame<'_>, body: Rect) {
        self.artifacts.invalidate_paint();
        let border = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme::ACCENT)
            .title(" Request revision ");
        let inner = border.inner(body);
        frame.render_widget(border, body);
        if inner.is_empty() {
            return;
        }
        let revision = &self
            .artifacts
            .revision
            .as_ref()
            .expect("composer open")
            .plan;
        let plan = &revision.artifact;
        let width = usize::from(inner.width);
        let display_name = |label: &str, value: &str| {
            surface::field(
                label,
                &clip_artifact_text(&safe_inline(value), width.saturating_sub(label.len() + 2)),
            )
        };
        let scope_label = match plan.params.scope_kind {
            ArtifactUnpublishScope::General => "General",
            ArtifactUnpublishScope::Subtree => "Subtree",
        };
        let audience = revision.authority.as_ref().map(|a| match a.handler {
            ProjectHandler::Director => {
                Line::styled("Director may see reply + excerpt", theme::ATTENTION)
            }
            ProjectHandler::Owner => Line::styled("You handle · stays in project", theme::MUTED),
        });
        let details = surface::rows(
            [
                display_name("Artifact", &plan.title),
                display_name("To creator", &plan.creator_name),
                surface::field("Creator ID", &plan.params.creator.0),
                surface::field(scope_label, &plan.params.scope.0),
                surface::field("Key", &plan.params.key),
                surface::field("Edition", &plan.params.publication.edition.to_string()),
            ]
            .into_iter()
            .chain(audience),
            inner.width,
        );
        let details_height = details.len().min(usize::from(inner.height - 1)) as u16;
        frame.render_widget(
            Paragraph::new(details),
            Rect {
                height: details_height,
                ..inner
            },
        );
        let field = Rect::new(
            inner.x,
            inner.y + details_height,
            inner.width,
            inner.height - details_height - 1,
        );
        let fits = !field.is_empty() && inner.width >= 14;
        if fits {
            self.artifacts.painted_selection =
                Some((self.artifacts.generation, self.artifacts.index));
        }
        let draft = self.artifacts.revision.as_ref().expect("composer open");
        let current = self.artifact_revision_plan_current(&draft.plan);
        let hint = match (fits, current, inner.width) {
            (true, true, 24..) => "Enter send · Esc cancel",
            (true, true, _) => "↵ send Esc back",
            (true, false, 27..) => "Target changed · Esc cancel",
            _ => "Esc cancel",
        };
        surface::draw_row(
            frame,
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            Line::styled(hint, theme::MUTED),
        );
        let draft = self.artifacts.revision.as_mut().expect("composer open");
        if let Some(cursor) = draw_inline(&mut draft.editor, field, frame.buffer_mut())
            && current
            && self.input_owner() == super::InputOwner::Pane
        {
            frame.set_cursor_position(cursor);
        }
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

fn artifact_hint(
    width: usize,
    copyable: bool,
    has_rows: bool,
    guarded: bool,
    revision: bool,
) -> &'static str {
    if guarded && revision {
        return match (width, copyable) {
            (81.., true) => {
                "r Request revision · Enter/y copy URL · u Unpublish · Ctrl+r refresh · Esc close"
            }
            (81.., false) => "r Request revision · u Unpublish · Ctrl+r refresh · Esc close",
            (53.., true) => "r Revise · ↵/y copy · u Unpublish ^R refresh Esc back",
            (43.., false) => "r Request revision · u Unpublish · Esc back",
            (38.., true) => "r Revise ↵/y copy u Unpublish Esc back",
            (33.., false) => "r Revise · u Unpublish · Esc back",
            (26.., true) => "r Revise ↵/y copy Esc back",
            _ => "r Revise · Esc",
        };
    }
    if guarded {
        return match (width >= 60, copyable) {
            (true, true) => "Enter/y copy URL · u Unpublish · Ctrl+r refresh · Esc close",
            (false, true) => "↵/y copy u Unpublish ^R refresh Esc back",
            (true, false) => "u Unpublish · Ctrl+r refresh · Esc close",
            (false, false) => "u Unpublish ^R refresh Esc close",
        };
    }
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

    fn authorized_revision_fixture(handler: ProjectHandler) -> App {
        let mut app = unpublish_fixture();
        let mut director = row("director");
        director.role = Role::Director;
        app.agents[0].parent_id = Some(director.id.clone());
        let authority = ProjectAuthority {
            lead_id: app.agents[0].id.clone(),
            director_id: director.id.clone(),
            revision: 7,
            handler,
        };
        for worker in &mut app.agents {
            worker.project_authority = Some(authority.clone());
        }
        app.agents.push(director);
        app.direct_snapshot(true);
        app.direct.live_supported = true;
        app.artifacts.scope = app.artifact_scope(&"agent-a".into(), false);
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn release_enter(app: &mut App) {
        app.key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
    }

    #[test]
    fn revision_composer_keeps_exact_target_and_one_deliberate_send_at_reference_sizes() {
        use ratatui::{Terminal, backend::TestBackend};

        for (width, height) in [(120, 24), (54, 28), (40, 22)] {
            let mut app = authorized_revision_fixture(ProjectHandler::Director);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            press(&mut app, KeyCode::Char('r'));
            assert!(
                !app.artifact_revision_composing(),
                "old daemon cannot start a request"
            );
            app.artifacts.revision_available = true;
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Char('r'));
            assert!(
                !app.artifact_revision_composing(),
                "new selection hasn't been painted"
            );
            terminal.draw(|frame| app.draw(frame)).unwrap();
            press(&mut app, KeyCode::Char('r'));
            let picker_rows = app.hit_rects.artifact_rows;
            app.mouse(
                crossterm::event::MouseEventKind::ScrollUp,
                picker_rows.x,
                picker_rows.y,
            );
            assert_eq!(
                app.artifacts.index, 1,
                "wheel can't change the pinned target"
            );
            app.key(KeyEvent::new_with_kind(
                KeyCode::Char('r'),
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            ));
            app.paste("Move the table\r\nand keep the original URL.");
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::Char('?'));
            assert!(
                app.leader.is_none() && !app.help,
                "text doesn't open global UI"
            );
            press(&mut app, KeyCode::Enter);
            assert!(
                app.pending.is_none(),
                "can't send before the target appears"
            );
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let rendered: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            for text in [
                "Request revision",
                "Creator ID: agent-b",
                "Subtree: agent-a",
                "one-row",
                "Edition: 2",
                "To creator: same name",
                "Director may see reply + excerpt",
                "and keep the original URL. ?",
                "Enter send · Esc cancel",
            ] {
                assert!(
                    rendered.contains(text),
                    "{width}x{height}: {text}: {rendered}"
                );
            }
            assert!(
                !rendered.contains("? keys"),
                "? types into the revision request"
            );
            press(&mut app, KeyCode::Enter);
            assert!(
                app.pending.is_none(),
                "holding Enter across paint cannot send"
            );
            release_enter(&mut app);
            press(&mut app, KeyCode::Enter);
            assert!(!app.artifact_revision_composing() && !app.artifact_review_open());
            let work = app
                .pending
                .take()
                .expect("one deliberate Enter queues the request");
            assert!(app.allow_reviewed_dispatch(&work));
            let Work::ArtifactRevision(plan, request) = work else {
                panic!("only the scoped revision RPC")
            };
            let sent = plan.params(request.clone());
            assert_eq!(sent.request, "Move the table\nand keep the original URL. ?");
            assert_eq!(sent.target.creator, "agent-b".into());
            assert_eq!(sent.target.scope, "agent-a".into());
            assert_eq!(sent.target.scope_kind, ArtifactUnpublishScope::Subtree);
            assert_eq!(
                sent.target.lineage,
                [
                    AgentId::from("agent-b"),
                    AgentId::from("agent-a"),
                    AgentId::from("director")
                ]
            );
            assert_eq!(sent.target.publication.instance, "instance-agent-b");
            assert_eq!(sent.target.publication.edition, 2);
            assert_eq!(sent.conversation_generation, 0);
            assert_eq!(
                sent.authority,
                Some(AuthorityFence {
                    lead_id: "agent-a".into(),
                    revision: 7
                })
            );
            assert_eq!(app.editor.text(), "an unsent draft");
            assert_eq!(app.selected, Some("agent-a".into()));
            app.artifact_revision_requested(*plan, request, Ok(ArtifactRevisionResult::Accepted));
            assert_eq!(app.notice_text(), "Revision request accepted");
            press(&mut app, KeyCode::Enter);
            assert!(
                app.pending.is_none(),
                "refresh doesn't replay or turn Enter into another action"
            );
        }
    }

    #[test]
    fn revision_composer_cancels_and_rejects_blank_or_oversized_requests() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = unpublish_fixture();
        app.artifacts.revision_available = true;
        let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('r'));
        app.paste("\t\r\n ");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none());
        assert!(app.notice_text().contains("Describe the changes"));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let footer: String = terminal.backend().buffer().content()[21 * 40..]
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(footer.contains("Describe the changes"), "{footer}");
        app.paste(&"語".repeat(REVISION_REQUEST_MAX_CHARS));
        release_enter(&mut app);
        press(&mut app, KeyCode::Enter);
        assert!(app.pending.is_none());
        assert!(app.notice_text().contains("4096 characters"));
        press(&mut app, KeyCode::Esc);
        assert!(!app.artifact_revision_composing());
        assert!(app.pending.is_none());
        assert_eq!(app.focus, Focus::Artifacts);
        assert_eq!(app.artifacts.index, 0);
        assert_eq!(app.editor.text(), "an unsent draft");
    }

    #[test]
    fn held_revision_restores_same_editable_target_without_replaying_enter() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = unpublish_fixture();
        app.artifacts.revision_available = true;
        let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('r'));
        app.paste("Keep this description");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        let Some(Work::ArtifactRevision(plan, request)) = app.pending.take() else {
            panic!("queued request")
        };
        app.artifact_revision_requested(*plan, request, Ok(ArtifactRevisionResult::Held));
        assert_eq!(app.notice_text(), "Revision held · not delivered");
        assert_eq!(
            app.artifacts.revision.as_ref().unwrap().editor.text(),
            "Keep this description"
        );
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        assert!(
            app.pending.is_none(),
            "held legacy Enter cannot submit again"
        );
        app.key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        assert!(
            app.pending.is_none(),
            "held typed Enter cannot submit again"
        );
        app.paste(" and add this note");
        release_enter(&mut app);
        press(&mut app, KeyCode::Enter);
        let Some(Work::ArtifactRevision(plan, request)) = app.pending.take() else {
            panic!("edited request")
        };
        assert_eq!(request, "Keep this description and add this note");
        press(&mut app, KeyCode::Down);
        terminal.draw(|frame| app.draw(frame)).unwrap();
        app.artifact_revision_requested(*plan, request, Ok(ArtifactRevisionResult::Held));
        assert!(
            !app.artifact_revision_composing(),
            "late receipt can't retarget picker"
        );
        assert_eq!(app.artifacts.index, 1);
    }

    #[test]
    fn topology_loss_keeps_revision_buffer_disarmed_until_escape() {
        use demi_protocol::daemon::{IdParams, Notification};
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = authorized_revision_fixture(ProjectHandler::Owner);
        app.artifacts.revision_available = true;
        app.artifacts.return_focus = Some(Focus::Input);
        let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('r'));
        app.paste("Edit the chart");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        app.notify(Notification::RowRemoved(IdParams {
            id: "agent-a".into(),
        }));
        assert!(app.artifact_revision_composing());
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        app.paste("DO NOT INSERT");
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(
            app.artifacts.revision.as_ref().unwrap().editor.text(),
            "Edit the chart"
        );
        assert!(app.pending.is_none());
        assert_eq!(app.selected, Some("director".into()));
        assert!(
            app.editor.text().is_empty(),
            "no text went to the fallback chat"
        );
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.focus, Focus::Transcript);
        assert!(!app.artifact_revision_composing());
    }

    #[test]
    fn revision_disarms_when_creator_handler_or_conversation_changes() {
        use demi_protocol::daemon::Notification;
        use ratatui::{Terminal, backend::TestBackend};

        for handler_changes in [true, false] {
            let mut app = authorized_revision_fixture(ProjectHandler::Owner);
            app.artifacts.revision_available = true;
            let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            press(&mut app, KeyCode::Char('r'));
            app.paste("Edit the chart");
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let rendered: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(rendered.contains("You handle · stays in project"));
            let mut creator = app.agents[0].clone();
            if handler_changes {
                let authority = creator.project_authority.as_mut().unwrap();
                authority.revision += 1;
                authority.handler = ProjectHandler::Director;
            } else {
                creator.conversation = Some(demi_protocol::conversation::Conversation {
                    generation: 1,
                    first_launch: 1,
                    launch: 1,
                    turn: 0,
                });
            }
            app.notify(Notification::Row(creator));
            terminal.draw(|frame| app.draw(frame)).unwrap();
            press(&mut app, KeyCode::Enter);
            assert!(
                app.pending.is_none(),
                "changed recipient invalidates the send"
            );
            assert!(
                app.artifact_revision_composing(),
                "draft stays visible until Esc"
            );
            assert!(
                app.artifacts.scope.is_none(),
                "can't silently re-arm against new recipient state"
            );
        }
    }

    #[test]
    fn revision_revalidates_after_send_and_does_not_replay_an_uncertain_result() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = unpublish_fixture();
        app.artifacts.revision_available = true;
        let mut terminal = Terminal::new(TestBackend::new(40, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Char('r'));
        app.paste("Please edit the diagram");
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter);
        let work = app.pending.take().expect("valid request");
        let Some(Ok(list)) = &mut app.artifacts.result else {
            panic!("loaded shelf")
        };
        list.receipts[0].publication.as_mut().unwrap().edition += 1;
        assert!(!app.allow_reviewed_dispatch(&work));
        assert!(app.notice_text().contains("request not sent"));

        let Work::ArtifactRevision(plan, request) = work else {
            panic!("scoped request")
        };
        app.artifact_revision_requested(*plan, request, Ok(ArtifactRevisionResult::Unconfirmed));
        assert!(app.notice_text().contains("check chat"));
        assert!(matches!(
            app.artifacts.take_due(),
            Some(Work::ArtifactsList(_))
        ));
        assert!(app.artifacts.take_due().is_none());
        assert!(app.pending.is_none());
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
    fn unpublish_enter_tail_cannot_copy_old_or_next_link() {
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
        assert!(copied.borrow().is_empty());

        app.artifact_unpublished(*plan, Ok(ArtifactUnpublishResult::Removed));
        let Some(Work::ArtifactsList(generation)) = app.artifacts.take_due() else {
            panic!("refresh due")
        };
        app.artifacts.complete(generation, Ok(next));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        press(&mut app, KeyCode::Enter); // Raw CR repeat with another row painted.
        assert!(copied.borrow().is_empty());

        app.key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        press(&mut app, KeyCode::Enter);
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
    fn unverified_or_old_receipts_are_copy_only_and_scope_change_disarms() {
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
            publication: None,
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
        app.artifacts_key(enter, false);
        assert!(clipboard.0.borrow().is_empty(), "not yet painted");
        terminal
            .draw(|frame| app.draw_artifacts(frame, frame.area()))
            .unwrap();
        assert_eq!(app.artifacts.scroll, 0, "all artifacts fit");
        app.artifacts_key(enter, false);
        assert_eq!(
            &*clipboard.0.borrow(),
            &["http://owner.invalid/review/".to_owned()]
        );
        assert_eq!(app.selected, Some(AgentId::from("agent-a")));
        assert_eq!(app.notice_text(), "Copied artifact URL");
        app.artifacts_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), false);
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
    fn artifact_footer_stays_inside_phone_width_and_reports_copy_availability() {
        use unicode_width::UnicodeWidthStr;

        for width in [40, 54, 80, 120] {
            for guarded in [false, true] {
                for revision in [false, true] {
                    let hint = artifact_hint(width, true, true, guarded, revision);
                    assert!(UnicodeWidthStr::width(hint) <= width, "{width}: {hint}");
                    assert!(
                        hint.contains("copy") && hint.contains("Esc"),
                        "{width}: {hint}"
                    );
                    if guarded && revision {
                        assert!(
                            hint.starts_with("r ") && hint.contains("u Unpublish"),
                            "{width}: {hint}"
                        );
                    }
                }
            }
        }
        assert!(artifact_hint(40, true, true, false, true).contains("copy URL"));
        assert!(!artifact_hint(40, false, false, false, true).contains("copy URL"));
    }
}
