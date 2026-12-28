//! Owner lifecycle commands and consequential reviews. Both bind to exact
//! local facts; a review additionally needs a painted accept action.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{AgentRow, HarnessId, Lifecycle};
use demi_protocol::daemon::{StopMode, WriterReview};
use demi_protocol::ids::{AgentId, RequestId};
use demi_render::{theme, wrap};
use ratatui::{Frame, layout::Rect, text::Line, widgets::Paragraph};

use super::board::safe_inline;
use super::direct::TransferExitState;
use super::help::LeaderAnchor;
use super::host::{HostAction, TreeOperation};
use super::message::{RecoveryOrigin, Severity};
use super::surface;
use super::tree::lifecycle_name;
use super::{
    App, AttachPhase, Confirmation, ConfirmationKind, Focus, NO_AGENT_SELECTED, ReviewDisarmed,
};
use crate::worker::Work;

#[derive(Clone, Copy)]
pub(super) enum ReviewAccept {
    Letter(char, &'static str),
    Enter(&'static str),
}

impl ReviewAccept {
    pub(super) fn key(self) -> KeyCode {
        match self {
            Self::Letter(ch, _) => KeyCode::Char(ch),
            Self::Enter(_) => KeyCode::Enter,
        }
    }

    pub(super) fn disarms(self, key: KeyEvent) -> bool {
        matches!(self, Self::Letter(..))
            && key.kind == KeyEventKind::Press
            && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
            && (key.code != self.key() || !key.modifiers.is_empty())
            && matches!(key.code, KeyCode::Char(ch) if !ch.is_control())
    }

    fn line(self) -> Line<'static> {
        match self {
            Self::Letter(ch, verb) => surface::action(&ch.to_string(), verb, theme::ACCENT),
            Self::Enter(verb) => surface::action("Enter", verb, theme::ACCENT),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentOperation {
    Attach,
    Interrupt,
    Resume,
    Kill,
}

// Keep an interrupt tied to the addressed chat and observed turn,
// without invalidating it on ordinary thinking/tool progress.
#[derive(PartialEq, Eq)]
struct InterruptScope {
    anchor: LeaderAnchor,
    last_settled: Option<u32>,
}

#[derive(PartialEq, Eq)]
pub(super) struct AgentPlan {
    operation: AgentOperation,
    focus: Focus,
    id: AgentId,
    name: String,
    generation: u32,
    lifecycle: Lifecycle,
    project: Vec<AgentId>,
    held: u32,
    resume_from_desk: bool,
    interrupt: Option<Box<InterruptScope>>,
    text: Vec<Line<'static>>,
}

impl AgentPlan {
    fn accept_action(&self) -> ReviewAccept {
        match self.operation {
            AgentOperation::Resume => ReviewAccept::Letter('r', "resume"),
            AgentOperation::Kill => ReviewAccept::Enter("kill"),
            AgentOperation::Attach | AgentOperation::Interrupt => {
                unreachable!("immediate operations do not open a review")
            }
        }
    }

    fn matches_work(&self, work: &Work) -> bool {
        match (self.operation, work) {
            (
                AgentOperation::Interrupt,
                Work::Interrupt {
                    id,
                    conversation_generation,
                },
            ) => self.id == *id && self.generation == *conversation_generation,
            (AgentOperation::Attach, Work::Action(HostAction::Attach(id)))
            | (
                AgentOperation::Kill,
                Work::Stop {
                    id,
                    mode: StopMode::Kill,
                    ..
                },
            ) => self.id == *id,
            _ => false,
        }
    }
}

/// Keep the exact owner target and the facts shown before Resume with the
/// command and its receipt. A review token cannot be applied to another plan.
pub(crate) struct ResumePlan {
    agent: AgentPlan,
    pub(crate) writer_review: Option<WriterReview>,
}

impl ResumePlan {
    pub(crate) fn id(&self) -> &AgentId {
        &self.agent.id
    }

    pub(super) fn name(&self) -> &str {
        &self.agent.name
    }

    pub(super) fn is_current(&self, app: &App) -> bool {
        app.agent_plan(AgentOperation::Resume, true).as_ref() == Ok(&self.agent)
    }

    fn review_lines(&self) -> Vec<Line<'static>> {
        let review = self.writer_review.as_ref().expect("writer review present");
        let mut lines = vec![
            surface::title("Confirm old writer stopped", theme::ACCENT),
            surface::field("Agent", self.name()),
            surface::field("Agent ID", &self.id().0),
            surface::field("Prior writer launch", &review.launch.to_string()),
            "A different boot was recorded, but the same machine could not be verified.".into(),
            Line::styled(
                "Confirm only if the old writer has stopped. Two writers can damage this session.",
                surface::CONSEQUENCE,
            ),
            "Confirmation lets Demi start a new writer for this agent.".into(),
        ];
        if self.agent.held > 0 {
            lines.push(Line::styled(
                format!(
                    "Resume may release held input. Held by Demi: {}.",
                    self.agent.held
                ),
                surface::CONSEQUENCE,
            ));
        }
        lines
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct ExitPlan {
    drafts: Vec<(AgentId, String)>,
    stashes: Vec<(AgentId, String)>,
    scoped_drafts: Vec<(String, String)>,
    topic_checks: Vec<String>,
    answer_checks: Vec<RequestId>,
    catalogue_checks: Vec<(AgentId, u64)>,
    attachment_checks: Vec<(AgentId, u64)>,
    project_create_checks: Vec<(AgentId, String)>,
    held_recovery_checks: Vec<demi_protocol::project::ProjectRecoverHeldParams>,
    review_notes: usize,
    transfers: Vec<(AgentId, String, TransferExitState)>,
    attach: Option<(AgentId, String, AttachPhase)>,
    operation: Option<(String, bool)>,
}

impl ExitPlan {
    fn needs_review(&self) -> bool {
        !self.drafts.is_empty()
            || !self.stashes.is_empty()
            || !self.scoped_drafts.is_empty()
            || !self.topic_checks.is_empty()
            || !self.answer_checks.is_empty()
            || !self.catalogue_checks.is_empty()
            || !self.attachment_checks.is_empty()
            || !self.project_create_checks.is_empty()
            || !self.held_recovery_checks.is_empty()
            || self.review_notes > 0
            || !self.transfers.is_empty()
            || self.attach.is_some()
            || self.operation.is_some()
    }

    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let warning = |message: String| Line::styled(message, surface::CONSEQUENCE);
        let mut lines = vec![
            surface::title("Quit Demi?", theme::ACCENT),
            Line::raw("Agents and the daemon keep running."),
        ];
        for (items, kind) in [(&self.drafts, "drafts"), (&self.stashes, "stashes")] {
            if !items.is_empty() {
                let mut names = items
                    .iter()
                    .take(3)
                    .map(|(_, name)| safe_inline(name))
                    .collect::<Vec<_>>();
                if items.len() > names.len() {
                    names.push(format!("+{} more", items.len() - names.len()));
                }
                lines.push(wrap::truncate(
                    surface::field(
                        &format!("Unsaved {kind} ({})", items.len()),
                        &names.join(", "),
                    ),
                    width,
                ));
            }
        }
        if !self.scoped_drafts.is_empty() {
            let mut names: Vec<_> = self
                .scoped_drafts
                .iter()
                .take(3)
                .map(|(_, label)| safe_inline(label))
                .collect();
            if self.scoped_drafts.len() > names.len() {
                names.push(format!("+{} more", self.scoped_drafts.len() - names.len()));
            }
            lines.push(wrap::truncate(
                surface::field(
                    &format!("Unsaved local work ({})", self.scoped_drafts.len()),
                    &names.join(", "),
                ),
                width,
            ));
        }
        if !self.topic_checks.is_empty() {
            lines.push(warning(format!(
                "Unconfirmed topic sends: {}.",
                self.topic_checks.len()
            )));
            lines.push("Local checks lost; verify before retry.".into());
        }
        if !self.answer_checks.is_empty() {
            lines.push(warning(format!(
                "Local answer checks lost ({}).",
                self.answer_checks.len()
            )));
        }
        if !self.catalogue_checks.is_empty() {
            lines.push(warning(format!(
                "Local command send checks lost ({}).",
                self.catalogue_checks.len()
            )));
        }
        if !self.attachment_checks.is_empty() {
            lines.push(warning(format!(
                "Local attachment send checks lost ({}).",
                self.attachment_checks.len()
            )));
        }
        if !self.project_create_checks.is_empty() {
            lines.push(warning(format!(
                "Local project start checks lost ({}).",
                self.project_create_checks.len()
            )));
        }
        if !self.held_recovery_checks.is_empty() {
            lines.push(warning(format!(
                "Local held recovery checks lost ({}).",
                self.held_recovery_checks.len()
            )));
            lines.push("If committed: see lead Overview.".into());
        }
        if self.review_notes > 0 {
            lines.push(warning(format!(
                "Review note drafts lost: {}.",
                self.review_notes
            )));
        }
        let count = |state| {
            self.transfers
                .iter()
                .filter(|(_, _, phase)| *phase == state)
                .count()
        };
        let queued = count(TransferExitState::Queued);
        let submitted = count(TransferExitState::Submitted);
        let unconfirmed = count(TransferExitState::Unconfirmed);
        if queued > 0 {
            lines.push(warning(format!("Unsent transfers dropped: {queued}.")));
        }
        if submitted + unconfirmed > 0 {
            lines.push(warning(format!(
                "Transfers: {submitted} pending, {unconfirmed} unconfirmed."
            )));
            lines.push("Local check IDs lost; no cancellation.".into());
        }
        if let Some((_, name, phase)) = &self.attach {
            let (state, consequence) = match phase {
                AttachPhase::Queued => ("queued locally", "Quit drops the unsent request."),
                AttachPhase::Waiting => {
                    ("handoff unconfirmed", "Quit does not cancel the request.")
                }
                AttachPhase::Ready => ("handback unconfirmed", "Quit does not reclaim the writer."),
            };
            let name = exit_label(
                safe_inline(name),
                width.saturating_sub("Attach to : .".len() + state.len()),
            );
            lines.push(warning(format!("Attach to {name}: {state}.")));
            lines.push(consequence.into());
        }
        if let Some((operation, queued)) = &self.operation {
            let prefix = if *queued {
                "Unsent"
            } else {
                "Awaiting receipt"
            };
            lines.push(wrap::truncate(surface::field(prefix, operation), width));
            lines.push(if *queued {
                "This command will be dropped.".into()
            } else {
                "Local receipt lost; quit won't cancel.".into()
            });
        }
        lines
    }
}

// Clip display-only names, not the inventory or its consequence text. A long
// recipient name must not hide the confirmation on the phone-sized sheet.
fn exit_label(text: String, width: usize) -> String {
    wrap::truncate(Line::raw(text), width)
        .spans
        .into_iter()
        .map(|s| s.content)
        .collect()
}

impl ReviewDisarmed {
    pub(super) fn label(self, name: &str) -> String {
        match self {
            Self::Input => format!("{name} disarmed by another key. Esc, then reopen."),
            Self::State => "Scope or state changed. Esc, then reopen the review.".into(),
        }
    }
}

impl ConfirmationKind {
    pub(super) fn accept_action(&self) -> ReviewAccept {
        match self {
            Self::Quit(_) => ReviewAccept::Letter('q', "quit TUI"),
            Self::Agent(plan) => plan.accept_action(),
            Self::Writer(_) => ReviewAccept::Letter('y', "Confirm & resume"),
            Self::Tree(job) => job.accept_action(),
            Self::Artifact(_) => ReviewAccept::Enter("unpublish"),
        }
    }

    pub(super) fn can_accept_with_pointer(&self) -> bool {
        !matches!(self, Self::Quit(_))
    }

    fn can_accept_while_pending(&self) -> bool {
        matches!(self, Self::Quit(_))
    }
}

impl App {
    pub(super) fn operation_label(&self, id: &AgentId, width: usize) -> String {
        self.agent_label(id, width)
    }

    pub(super) fn session_snapshot_ready(&self) -> Result<(), &'static str> {
        if !self.link.connected {
            return Err("Session operations are unavailable while offline");
        }
        if self.link.lists_due || self.link.snapshot_inflight {
            return Err("Agent registry is refreshing; try again after it loads");
        }
        Ok(())
    }

    fn reviewed_row(&self) -> Option<&AgentRow> {
        let id = self.selected.as_ref()?;
        self.agents.iter().find(|row| row.id == *id)
    }

    pub(super) fn invoke_agent_plan(&mut self, plan: AgentPlan) {
        if plan.operation == AgentOperation::Kill || plan.held > 0 {
            self.open_operation_review(ConfirmationKind::Agent(plan));
        } else {
            self.queue_agent_plan(plan);
        }
    }

    fn queue_agent_plan(&mut self, plan: AgentPlan) {
        let id = plan.id.clone();
        let queued = match plan.operation {
            AgentOperation::Attach => {
                self.start_action(HostAction::Attach(id));
                self.action.is_some()
            }
            AgentOperation::Interrupt => self.queue_interrupt(id, plan.generation),
            AgentOperation::Resume => {
                self.queue(Work::Resume(Box::new(ResumePlan {
                    agent: plan,
                    writer_review: None,
                })));
                return;
            }
            AgentOperation::Kill => self.queue(Work::Stop {
                id,
                mode: StopMode::Kill,
                before: Some(plan.lifecycle.clone()),
                conversation_generation: plan.generation,
            }),
        };
        if queued {
            self.queued_operations.push(plan);
        }
    }

    pub(super) fn attach_command_available(&self) -> bool {
        self.agent_plan(AgentOperation::Attach, false).is_ok()
    }

    pub(super) fn attach_command_hint(&self) -> &'static str {
        if self.attach_command_available() {
            " Use Pi's TUI (Space a a)."
        } else {
            " Attach isn't available here."
        }
    }

    pub(super) fn agent_plan(
        &self,
        operation: AgentOperation,
        dispatching: bool,
    ) -> Result<AgentPlan, String> {
        self.session_snapshot_ready()?;
        let resume_from_desk = operation == AgentOperation::Resume && self.desk_is_open();
        let row = if resume_from_desk {
            self.desk_resume_target()
                .ok_or("Select General to resume its director")?
        } else {
            if operation == AgentOperation::Resume && !self.has_addressed_chat() {
                return Err("Open an addressed chat or select General in the Desk".into());
            }
            self.reviewed_row().ok_or(NO_AGENT_SELECTED)?
        };
        if !self.conversation_row_current(&row.id) {
            return Err("Conversation is refreshing; no action taken".into());
        }
        if self
            .agents
            .iter()
            .filter(|candidate| candidate.id == row.id)
            .count()
            != 1
        {
            return Err("Agent registration is ambiguous; no action taken".into());
        }
        let name = self.operation_label(&row.id, 24);
        let mut project = Vec::new();
        let mut parent = row.parent_id.as_ref();
        let mut lead = None;
        while let Some(id) = parent {
            if project.contains(id) || *id == row.id {
                return Err("Agent ancestry is no longer valid".into());
            }
            project.push(id.clone());
            let Some(ancestor) = self.agents.iter().find(|agent| agent.id == *id) else {
                break;
            };
            if ancestor.parent_id.is_some() || lead.is_none() {
                lead = Some(self.operation_label(&ancestor.id, 22));
            }
            parent = ancestor.parent_id.as_ref();
        }
        let scope = lead.map_or_else(
            || "One agent".to_owned(),
            |lead| format!("{lead} · one agent"),
        );
        let state = lifecycle_name(&row.lifecycle);
        let state = state
            .split_once(':')
            .map_or(state.as_str(), |(status, _)| status);
        let mut text = match operation {
            AgentOperation::Attach => {
                if row.harness != HarnessId::Pi {
                    return Err(format!(
                        "Attach to {name} unavailable: this is not a Pi agent"
                    ));
                }
                if !dispatching && self.action.is_some() {
                    return Err("A terminal handoff is already pending".into());
                }
                if matches!(
                    row.lifecycle,
                    Lifecycle::Failed { .. } | Lifecycle::Starting | Lifecycle::Queued
                ) {
                    return Err(format!("Attach to {name} unavailable while {state}"));
                }
                Vec::new()
            }
            AgentOperation::Resume => {
                if matches!(
                    row.lifecycle,
                    Lifecycle::Running
                        | Lifecycle::Attached
                        | Lifecycle::Queued
                        | Lifecycle::Starting
                ) {
                    return Err(format!("Resume {name} unavailable while {state}"));
                }
                vec![
                    surface::title(&format!("Resume · {name}"), theme::ACCENT),
                    surface::field("Agent ID", &row.id.0),
                    surface::field("Scope", &format!("{scope} · {state}")),
                    Line::styled(
                        format!("Resume may release held input. Held by Demi: {}.", row.held),
                        surface::CONSEQUENCE,
                    ),
                    "Targeted Resume may repair the writer or workspace. Wake is promptless."
                        .into(),
                ]
            }
            AgentOperation::Interrupt => {
                if !self.has_addressed_chat() || self.tree_interrupt_pending(&row.id) {
                    return Err(format!("Interrupt {name} unavailable"));
                }
                if let Some(reason) = self.tree_skip_reason(TreeOperation::Interrupt, row) {
                    return Err(format!("Interrupt {name} unavailable: {reason}"));
                }
                Vec::new()
            }
            AgentOperation::Kill => {
                if !matches!(
                    row.lifecycle,
                    Lifecycle::Running
                        | Lifecycle::Starting
                        | Lifecycle::Queued
                        | Lifecycle::Parked { .. }
                ) {
                    return Err(format!("Kill {name} unavailable while {state}"));
                }
                vec![surface::title(&format!("Kill {name}?"), theme::ERROR), surface::field("Agent ID", &row.id.0), surface::field("Scope", &format!("{scope} · {state}")),
                    "End this agent's work or cancel its startup. Keep its log and workspace. Descendants are not targeted.".into()]
            }
        };
        if operation == AgentOperation::Resume && row.workspace_stale {
            text.push(Line::styled(
                "Workspace is marked stale. The daemon may repair it before starting the writer.",
                surface::CONSEQUENCE,
            ));
        }
        if matches!(operation, AgentOperation::Resume | AgentOperation::Kill)
            && self.issue_categories().any(|(origin, check)| {
                check
                    && match origin {
                        RecoveryOrigin::Mutation(_, id)
                        | RecoveryOrigin::TopicSend(id, _)
                        | RecoveryOrigin::Attach(id)
                        | RecoveryOrigin::Send(id) => id == &row.id,
                        _ => false,
                    }
            })
        {
            text.push(Line::styled(
                "This agent has an unconfirmed operation. Check it in Issues before retrying.",
                surface::CONSEQUENCE,
            ));
        }
        // Surface known barriers without inferring capacity, pending delivery,
        // or actual writer readiness from a registry row.
        if operation == AgentOperation::Kill && (!row.queued.is_empty() || row.open_requests > 0) {
            text.push(Line::styled(
                format!(
                    "{} queued in Pi · {} open request(s)",
                    row.queued.len(),
                    row.open_requests
                ),
                surface::CONSEQUENCE,
            ));
        }
        Ok(AgentPlan {
            operation,
            focus: self.focus,
            id: row.id.clone(),
            name: row.name.clone(),
            generation: self.conversation_generation(&row.id),
            lifecycle: row.lifecycle.clone(),
            project,
            resume_from_desk,
            interrupt: (operation == AgentOperation::Interrupt).then(|| {
                Box::new(InterruptScope {
                    anchor: self.leader_anchor(),
                    last_settled: row.last_settled_turn.as_ref().map(|turn| turn.turn),
                })
            }),
            held: if operation == AgentOperation::Resume {
                row.held
            } else {
                0
            },
            text,
        })
    }

    fn exit_plan(&self) -> ExitPlan {
        let topic_bound = self.bound_topic().is_some();
        let mut scoped_drafts = self.exit_topic_drafts();
        scoped_drafts.extend(self.exit_request_drafts());
        scoped_drafts.extend(self.exit_project_prompt_drafts());
        let mut drafts: Vec<_> = self
            .drafts
            .iter()
            .filter(|(id, draft)| {
                (topic_bound || Some(*id) != self.editor_agent.as_ref())
                    && !draft.editor.text().is_empty()
            })
            .map(|(id, _)| (id.clone(), self.agent_name(id)))
            .collect();
        if !topic_bound && !self.editor.text().is_empty() {
            if let Some(id) = &self.editor_agent {
                drafts.push((id.clone(), self.agent_name(id)));
            } else {
                scoped_drafts.push(("unbound".into(), "Unbound draft".into()));
            }
        }
        for id in self.attachment_draft_ids() {
            if !drafts.iter().any(|(at, _)| at == id) {
                drafts.push((id.clone(), self.agent_name(id)));
            }
        }
        scoped_drafts.sort();
        let mut stashes: Vec<_> = self
            .prompt_stashes
            .keys()
            .map(|id| (id.clone(), self.agent_name(id)))
            .collect();
        for list in [&mut drafts, &mut stashes] {
            list.sort_by(|(left, _), (right, _)| left.0.cmp(&right.0));
        }
        ExitPlan {
            drafts,
            stashes,
            scoped_drafts,
            topic_checks: self.exit_unconfirmed_topic_operations(),
            answer_checks: self.exit_answer_checks(),
            catalogue_checks: self.exit_catalogued_send_checks(),
            attachment_checks: self.attachment_exit_checks(),
            project_create_checks: self.exit_project_create_checks(),
            held_recovery_checks: self.exit_held_recovery_checks(),
            review_notes: self.staged_review_notes.len(),
            transfers: self.exit_project_transfers(),
            attach: self.action.as_ref().and_then(|a| {
                Some((
                    a.agent.clone(),
                    self.agent_name(&a.agent),
                    a.attach_phase()?,
                ))
            }),
            operation: self.exit_pending_operation(),
        }
    }

    pub(super) fn request_quit(&mut self) {
        let plan = self.exit_plan();
        if plan.needs_review() {
            self.open_operation_review(ConfirmationKind::Quit(Box::new(plan)));
        } else {
            self.quit = true;
        }
    }

    pub(super) fn open_operation_review(&mut self, kind: ConfirmationKind) {
        self.transcript_drag = None;
        self.quit_confirmation = Some(Confirmation::new(kind));
        self.dirty = true;
    }

    pub(super) fn artifact_review_open(&self) -> bool {
        self.quit_confirmation
            .as_ref()
            .is_some_and(|confirm| matches!(confirm.kind, ConfirmationKind::Artifact(_)))
    }

    pub(super) fn disarm_review_for_paste(&mut self) {
        if let Some(confirm) = &mut self.quit_confirmation {
            if matches!(
                confirm.kind,
                ConfirmationKind::Artifact(_) | ConfirmationKind::Writer(_)
            ) {
                confirm.disarmed.get_or_insert(ReviewDisarmed::Input);
                confirm.clear_hits();
                self.dirty = true;
            } else {
                confirm.pressed_accept = false;
            }
        }
    }

    pub(super) fn refresh_confirmation(&mut self) {
        let Some(confirm) = &self.quit_confirmation else {
            return;
        };
        // Once disarmed, the review owns the rest of that input until Esc.
        if confirm.disarmed.is_some() {
            return;
        }
        let valid = match &confirm.kind {
            ConfirmationKind::Quit(previous) => {
                let current = self.exit_plan();
                if !current.needs_review() {
                    self.cancel_confirmation();
                    self.notice(Severity::Info, "Nothing local at risk now; Space q quits.");
                } else if previous.as_ref() != &current {
                    self.quit_confirmation =
                        Some(Confirmation::new(ConfirmationKind::Quit(Box::new(current))));
                    self.dirty = true;
                }
                return;
            }
            ConfirmationKind::Agent(plan) => {
                self.agent_plan(plan.operation, false).as_ref() == Ok(plan)
            }
            ConfirmationKind::Writer(plan) => plan.is_current(self),
            ConfirmationKind::Tree(job) => self.tree_job_is_current(job),
            ConfirmationKind::Artifact(plan) => self.artifact_plan_current(plan),
        };
        if !valid {
            if matches!(confirm.kind.accept_action(), ReviewAccept::Letter(..))
                || matches!(confirm.kind, ConfirmationKind::Artifact(_))
            {
                let confirm = self.quit_confirmation.as_mut().expect("review present");
                confirm.disarmed = Some(ReviewDisarmed::State);
                confirm.clear_hits();
                self.dirty = true;
                return;
            }
            self.quit_confirmation = None;
            self.notice(
                Severity::Warning,
                "Scope or state changed; reopen the operation to review it. Nothing was sent.",
            );
        }
    }

    pub(super) fn confirmation_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        self.refresh_confirmation();
        if let Some(confirm) = &mut self.quit_confirmation {
            let stray_text = matches!(confirm.kind, ConfirmationKind::Artifact(_))
                && matches!(key.code, KeyCode::Char(ch) if !ch.is_control())
                && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT);
            if stray_text || confirm.kind.accept_action().disarms(key) {
                // A phrase entered in the wrong pane may start a review.
                // Don't let a later matching letter or the burst's tail escape it.
                confirm.disarmed.get_or_insert(ReviewDisarmed::Input);
                confirm.clear_hits();
                self.dirty = true;
                return;
            }
            if !key.modifiers.is_empty() {
                return;
            }
            confirm.pressed_accept = false;
            match key.code {
                KeyCode::Esc => self.cancel_confirmation(),
                code if code == confirm.kind.accept_action().key() => self.accept_confirmation(),
                _ => {}
            }
        }
    }

    pub(super) fn accept_confirmation(&mut self) {
        if !self.drain_feed() {
            return;
        }
        self.refresh_confirmation();
        let blocked = self.mutation_pending();
        let Some(confirm) = self.quit_confirmation.take_if(|confirm| {
            confirm.disarmed.is_none()
                && !confirm.accept.is_empty()
                && (!blocked || confirm.kind.can_accept_while_pending())
        }) else {
            return;
        };
        match confirm.kind {
            ConfirmationKind::Quit(_) => self.quit = true,
            ConfirmationKind::Tree(job) => self.queue_tree(job),
            ConfirmationKind::Agent(plan) => self.queue_agent_plan(plan),
            ConfirmationKind::Writer(plan) => {
                self.queue(Work::Resume(plan));
            }
            ConfirmationKind::Artifact(plan) => {
                if self.queue(Work::ArtifactUnpublish(plan)) {
                    self.artifacts.fence_enter_after_artifact_action = true;
                }
            }
        }
        self.dirty = true;
    }

    pub(super) fn cancel_confirmation(&mut self) {
        self.quit_confirmation = None;
        self.dirty = true;
    }

    #[cfg(test)]
    pub(super) fn kill_armed(&self) -> bool {
        matches!(
            self.quit_confirmation.as_ref().map(|c| &c.kind),
            Some(ConfirmationKind::Agent(AgentPlan {
                operation: AgentOperation::Kill,
                ..
            }))
        )
    }

    pub(super) fn take_queued_agent_plan(&mut self, work: &Work) -> Option<AgentPlan> {
        let index = self
            .queued_operations
            .iter()
            .position(|plan| plan.matches_work(work))?;
        Some(self.queued_operations.remove(index))
    }

    /// Check the last local facts again before an exact lifecycle operation
    /// leaves the mailbox. The RPC/actor still arbitrates effective readiness.
    pub(super) fn allow_reviewed_dispatch(&mut self, work: &Work) -> bool {
        if let Some(plan) = self.take_queued_agent_plan(work)
            && (!self.drain_feed() || self.agent_plan(plan.operation, true).as_ref() != Ok(&plan))
        {
            if plan.operation == AgentOperation::Attach {
                self.action = None;
            }
            self.clear_mutation_progress();
            self.notice(
                Severity::Warning,
                "Scope or state changed before dispatch. Nothing was sent.",
            );
            return false;
        }
        if let Work::Resume(plan) = work
            && (!self.drain_feed() || !plan.is_current(self))
        {
            self.clear_mutation_progress();
            self.notice(
                Severity::Warning,
                "Resume target changed before dispatch. Nothing was sent.",
            );
            return false;
        }
        if let Work::ArtifactUnpublish(plan) = work
            && (!self.drain_feed() || !self.artifact_plan_current(plan))
        {
            self.clear_mutation_progress();
            self.notice(
                Severity::Warning,
                "Artifact selection changed · Unpublish not attempted",
            );
            return false;
        }
        if let Work::ArtifactRevision(plan, _) = work
            && (!self.drain_feed() || !self.artifact_revision_plan_current(plan))
        {
            self.clear_mutation_progress();
            self.notice(
                Severity::Warning,
                "Artifact selection changed · revision request not sent",
            );
            return false;
        }
        self.allow_remove_dispatch(work)
    }

    fn operation_review_text(&self, width: usize) -> Option<(Line<'static>, Vec<Line<'static>>)> {
        let confirm = self.quit_confirmation.as_ref()?;
        let mut button = confirm.kind.accept_action().line();
        let mut text = match &confirm.kind {
            ConfirmationKind::Quit(plan) => plan.lines(width),
            ConfirmationKind::Agent(plan) => plan.text.clone(),
            ConfirmationKind::Writer(plan) => plan.review_lines(),
            ConfirmationKind::Tree(job) => job.review_lines(),
            ConfirmationKind::Artifact(plan) => plan.review_lines(width),
        };
        if let Some(reason) = confirm.disarmed {
            button = Line::default();
            text.truncate(1);
            let name = if matches!(confirm.kind, ConfirmationKind::Quit(_)) {
                "Quit"
            } else {
                "Review"
            };
            let message = if matches!(confirm.kind, ConfirmationKind::Writer(_))
                && reason == ReviewDisarmed::State
            {
                "Writer review expired. Esc, then use Resume again.".into()
            } else {
                reason.label(name)
            };
            text.push(Line::styled(message, surface::CONSEQUENCE));
        } else if confirm.held_enter_hint {
            text.push(Line::styled(
                "Release Enter, then press it again.",
                theme::MUTED,
            ));
        }
        if self.mutation_pending() && !confirm.kind.can_accept_while_pending() {
            button = Line::default();
            text.push(Line::styled(
                "Waiting for the current command.",
                theme::MUTED,
            ));
        }
        Some((button, text))
    }

    pub(super) fn draw_quit_confirmation(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.refresh_confirmation();
        let Some((button, mut text)) = self.operation_review_text(area.width.into()) else {
            return;
        };
        let Some(confirm) = &mut self.quit_confirmation else {
            return;
        };
        let title = text.remove(0);
        let (deck, scope_rows) = match &confirm.kind {
            ConfirmationKind::Quit(_) => ("Local drafts and checks", 1),
            ConfirmationKind::Agent(plan) if plan.operation == AgentOperation::Kill => {
                ("One agent · keep logs and workspace", 2)
            }
            ConfirmationKind::Agent(_) => ("Review held input", 2),
            ConfirmationKind::Writer(_) => ("Writer recovery · one agent", 3),
            ConfirmationKind::Tree(_) => ("One branch · eligible agents only", 2),
            ConfirmationKind::Artifact(_) => ("One publication · cannot be undone", 5),
        };
        let cancel_button = surface::action("Esc", "Cancel", theme::MUTED);
        let accept_width = button.width();
        let cancel_offset = accept_width + usize::from(accept_width > 0) * 2;
        // Scope reviews replace the entire pane without sacrificing phone-width columns.
        let body =
            surface::sheet_with_deck(frame, area, title, Some(Line::styled(deck, theme::MUTED)));
        let mut lines = surface::rows(text.drain(..scope_rows.min(text.len())), body.width);
        let effects = surface::rows(text, body.width);
        if confirm.disarmed.is_none()
            && !effects.is_empty()
            && lines.len() + effects.len() + 2 < usize::from(body.height)
        {
            lines.extend([
                Line::default(),
                surface::title("What changes", theme::ACCENT),
            ]);
        }
        lines.extend(effects);
        let fits = !body.is_empty()
            && cancel_offset + cancel_button.width() <= usize::from(body.width)
            && lines.len() < usize::from(body.height);
        if !fits {
            confirm.clear_hits();
            if !body.is_empty() {
                surface::draw_row(
                    frame,
                    Rect { height: 1, ..body },
                    Line::styled("Resize or Esc to cancel", surface::CONSEQUENCE),
                );
            }
            return;
        }
        frame.render_widget(Paragraph::new(lines), body);
        let y = body.bottom() - 1;
        let accept = Rect::new(body.x, y, accept_width as u16, 1);
        let cancel = Rect::new(
            body.x + cancel_offset as u16,
            y,
            cancel_button.width() as u16,
            1,
        );
        if confirm.area != area || confirm.accept != accept || confirm.cancel != cancel {
            confirm.pressed_accept = false;
        }
        confirm.area = area;
        confirm.accept = accept;
        confirm.cancel = cancel;
        surface::draw_row(frame, accept, button);
        surface::draw_row(frame, cancel, cancel_button);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{FakeHost, app};
    use crate::worker::{ActionEvent, Worker};
    use demi_protocol::attach::LeaseState;
    use ratatui::{Terminal, backend::TestBackend};
    use std::sync::mpsc;

    #[test]
    fn lifecycle_sheets_are_full_width_and_do_not_consume_the_editor() {
        for (width, height) in [(40, 22), (54, 28), (40, 40), (80, 24), (120, 24)] {
            for text in ["Resume", "Kill agent-a", "Quit Demi?"] {
                let mut app = app();
                app.editor.set_text("preserve this draft");
                match text {
                    "Resume" => {
                        app.agents[0].lifecycle = Lifecycle::Interrupted { reason: None };
                        app.agents[0].held = 1;
                        app.invoke_agent_plan(
                            app.agent_plan(AgentOperation::Resume, false).unwrap(),
                        );
                    }
                    "Kill agent-a" => {
                        app.invoke_agent_plan(app.agent_plan(AgentOperation::Kill, false).unwrap())
                    }
                    _ => app.request_quit(),
                }
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|f| app.draw(f)).unwrap();
                let review = app.quit_confirmation.as_ref().unwrap();
                assert!(!review.accept.is_empty(), "{width}x{height}: {text}");
                assert_eq!(review.area, Rect::new(0, 0, width, height));
                assert_eq!(app.editor.text(), "preserve this draft");
                let buffer = terminal.backend().buffer();
                let title = &buffer[(0, 0)];
                let action = &buffer[(review.accept.x, review.accept.y)];
                assert_eq!(title.symbol(), &text[..1]);
                assert_eq!(
                    title.fg,
                    if text.starts_with("Kill") {
                        ratatui::style::Color::Red
                    } else {
                        theme::ACCENT_COLOR
                    }
                );
                assert!(title.modifier.contains(ratatui::style::Modifier::BOLD));
                assert!(action.modifier.contains(ratatui::style::Modifier::BOLD));
            }
        }
    }

    #[test]
    fn busy_quit_inventory_fits_the_phone_without_omitting_consequences() {
        let long = "長い名前".repeat(80);
        let lead = AgentId::from("lead");
        let plan = ExitPlan {
            drafts: vec![(lead.clone(), long.clone())],
            stashes: vec![(lead.clone(), long.clone())],
            scoped_drafts: vec![("topic".into(), long.clone())],
            topic_checks: vec!["topic-op".into()],
            answer_checks: vec!["request".into()],
            catalogue_checks: vec![(lead.clone(), 2)],
            attachment_checks: vec![],
            project_create_checks: vec![(lead.clone(), "project-op".into())],
            held_recovery_checks: vec![demi_protocol::project::ProjectRecoverHeldParams {
                id: lead.clone(),
                authority: demi_protocol::authority::AuthorityFence {
                    lead_id: lead.clone(),
                    revision: 4,
                },
                expected_held_recovery: "batch".into(),
            }],
            review_notes: 8,
            transfers: [
                TransferExitState::Queued,
                TransferExitState::Submitted,
                TransferExitState::Unconfirmed,
            ]
            .into_iter()
            .enumerate()
            .map(|(i, state)| (AgentId(format!("lead-{i}")), format!("op-{i}"), state))
            .collect(),
            attach: Some((lead.clone(), long.clone(), AttachPhase::Ready)),
            operation: Some((long, true)),
        };
        let styled = plan.lines(40);
        let lines: Vec<_> = styled.iter().map(ToString::to_string).collect();
        assert!(
            lines
                .iter()
                .any(|line| line == "Unconfirmed topic sends: 1.")
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "Local checks lost; verify before retry.")
        );
        assert!(lines.iter().any(|l| l.starts_with("Unsaved stashes (1):")));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Quit does not reclaim the writer"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Local check IDs lost; no cancellation"))
        );
        let rows = surface::rows(styled.into_iter().skip(1), 40).len();
        assert!(rows <= 19, "body needs {rows} rows inside a 40×22 terminal");
    }

    #[test]
    fn quit_warns_about_queued_or_unsettled_project_rename_until_receipt() {
        use crate::app::host::DeskWrite;
        let mut app = app();
        app.queue(Work::DeskWrite(DeskWrite::RenameProject(
            demi_protocol::project::ProjectRenameParams {
                director_id: "director".into(),
                lead_id: "agent-a".into(),
                expected_name_revision: 1,
                name: "New title".into(),
            },
        )));
        app.request_quit();
        assert!(!app.quit);
        let (_, lines) = app.operation_review_text(40).unwrap();
        assert!(
            lines
                .iter()
                .any(|l| l.to_string().starts_with("Unsent: Project rename"))
        );
        let (events, _rx) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            send_gate: Default::default(),
            subscribe_gate: None,
            send_error: None,
        })
        .unwrap();
        app.pump(&worker);
        assert!(app.pending.is_none() && app.mutation_pending());
        app.refresh_confirmation();
        let (_, lines) = app.operation_review_text(40).unwrap();
        assert!(lines.iter().any(|l| {
            l.to_string()
                .starts_with("Awaiting receipt: Project rename")
        }));
        app.complete(
            worker
                .replies
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
        );
        app.refresh_confirmation();
        assert!(
            !app.quit && app.quit_confirmation.is_none(),
            "settlement doesn't auto-quit"
        );
        app.request_quit();
        assert!(app.quit && app.quit_confirmation.is_none());
    }

    #[test]
    fn canceling_a_queued_kill_does_not_consume_the_next_review() {
        let (mut app, _feed) = crate::app::test_support::connected_app();
        let (events, _rx) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            send_gate: Default::default(),
            subscribe_gate: None,
            send_error: None,
        })
        .unwrap();
        let mut row = app.agents[0].clone();
        row.role = demi_protocol::agent::Role::Director;
        row.conversation = Some(demi_protocol::conversation::Conversation {
            generation: 0,
            first_launch: 1,
            launch: 1,
            turn: 0,
        });
        app.notify(demi_protocol::daemon::Notification::Row(row.clone()));
        app.queue_agent_plan(app.agent_plan(AgentOperation::Kill, false).unwrap());
        row.conversation = Some(demi_protocol::conversation::Conversation {
            generation: 1,
            first_launch: 2,
            launch: 2,
            turn: 0,
        });
        app.notify(demi_protocol::daemon::Notification::Row(row));
        app.pump(&worker);
        assert!(app.notice_text().contains("action not attempted"));
        assert!(!app.mutation_pending());

        app.queue_agent_plan(app.agent_plan(AgentOperation::Kill, false).unwrap());
        app.pump(&worker);
        assert!(
            app.mutation_pending(),
            "a confirmed Kill for the new conversation must dispatch: {}",
            app.notice_text()
        );
        assert!(matches!(
            worker
                .replies
                .recv_timeout(std::time::Duration::from_secs(2)),
            Ok(crate::worker::Completion::Stopped { .. })
        ));
    }

    #[test]
    fn attach_checks_the_same_agent_again_before_dispatch() {
        let mut app = app();
        app.invoke_agent_plan(app.agent_plan(AgentOperation::Attach, false).unwrap());
        assert!(app.quit_confirmation.is_none());
        let work = Work::Action(app.action.as_mut().unwrap().request.take().unwrap());
        app.agents[0].lifecycle = Lifecycle::Attached;
        assert!(
            !app.allow_reviewed_dispatch(&work),
            "a new lease state needs a fresh chord"
        );
        assert!(app.action.is_none());
        assert_eq!(app.selected, Some("agent-a".into()));
    }

    #[test]
    fn resume_will_not_dispatch_after_held_input_appears_in_the_feed() {
        let (mut app, tx) = crate::app::test_support::connected_app();
        app.agents[0].lifecycle = Lifecycle::Interrupted { reason: None };
        app.invoke_agent_plan(app.agent_plan(AgentOperation::Resume, false).unwrap());
        let work = app.pending.take().unwrap();
        let mut row = app.agents[0].clone();
        row.held = 1;
        tx.send(crate::worker::Feed::Note(
            demi_protocol::daemon::Notification::Row(row),
        ))
        .unwrap();
        assert!(!app.allow_reviewed_dispatch(&work));
        assert!(app.quit_confirmation.is_none());
    }

    #[test]
    fn pi_detach_and_confirmed_writer_return_do_not_modify_drafts() {
        for state in [
            LeaseState::Attached,
            LeaseState::Completed,
            LeaseState::Resuming,
        ] {
            let mut app = app();
            app.link.state = crate::app::Link::Up;
            app.editor.set_text("still unsent");
            app.start_action(HostAction::Attach("agent-a".into()));
            let (events, rx) = mpsc::channel();
            let pending = app.action.as_mut().unwrap();
            pending.request = None;
            pending.events = Some(rx);
            events
                .send(ActionEvent::Done(Ok(crate::app::ActionOutput::Attach {
                    state,
                    detail: "typed lease receipt".into(),
                    command_failed: false,
                })))
                .unwrap();
            let (events, _rx) = mpsc::channel();
            let worker = Worker::start(FakeHost {
                events,
                send_gate: Default::default(),
                subscribe_gate: None,
                send_error: None,
            })
            .unwrap();
            app.pump(&worker);
            assert!(app.action.is_none());
            assert_eq!(app.editor.text(), "still unsent");
            let outcome = match state {
                LeaseState::Attached => "Pi still owns",
                LeaseState::Completed => "Writer returned to Demi",
                LeaseState::Resuming => "not yet ready",
                _ => unreachable!(),
            };
            assert!(app.notice_text().contains(outcome), "{}", app.notice_text());
            if state == LeaseState::Resuming {
                assert!(
                    app.issue_categories().any(|(origin, check)| {
                        check && matches!(origin, RecoveryOrigin::Attach(id) if id.0 == "agent-a")
                    }),
                    "the informational rejoin Check remains in Issues"
                );
            }
            app.editor.set_text("");
            app.request_quit();
            assert!(
                app.quit && app.quit_confirmation.is_none(),
                "no local attach intent or draft remains after {state:?}"
            );
        }
    }
}
