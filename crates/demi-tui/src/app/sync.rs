use super::fresh::row_generation;
use super::host::{
    ActionOutput, DeskWrite, OperationError, OperationResult, Snapshot, Subscription,
};
use super::message::{RecoveryOrigin, Severity};
use super::text::session_summary;
use super::tree::lifecycle_name;
use super::{
    AgentDraft, App, AttachPhase, DirectorCreateDialog, Focus, Foreground, Hydration, InputOwner,
    Link, NO_THINKING_LEVELS, NOTES_PER_TURN, Picker, PickerIntent, PickerKind, RECONNECT,
    disconnected_status,
};
use crate::worker::{
    ActionEvent, Completion, Feed, Receipt, ReceiptId, Work, Worker, spawn_action, spawn_feed,
};
use demi_protocol::agent::{Lifecycle, Role, RunStatus};
use demi_protocol::attach::LeaseState;
use demi_protocol::control::{AgentControl, AgentControlResult, ModelsResult};
use demi_protocol::daemon::{
    Disposition, InterruptResult, Notification, ResumeResult, SendMode, StopMode,
};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::history::{TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId, WorkspaceId};
use demi_protocol::topics::TopicId;
use demi_protocol::transcript::Transcript;
use demi_render::TranscriptView;
use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{TryRecvError, TrySendError};
use std::time::Instant;

/// Only an admitted command on the command mailbox owns this lane. Detached
/// receipt threads never release it, and disconnect means no future commands.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommandLane {
    #[default]
    Idle,
    Background,
    Owner,
    Closed,
}

#[derive(PartialEq, Eq)]
struct RegistryAddress {
    id: AgentId,
    parent: Option<AgentId>,
    role: Role,
    workspace: Option<WorkspaceId>,
    director: Option<AgentId>,
    lead: Option<AgentId>,
    topic: Option<TopicId>,
}

#[derive(Clone, Debug)]
pub(super) struct Epoch {
    id: AgentId,
    generation: u32,
}

pub(super) struct SendWait {
    pub key: ReceiptId,
    pub id: AgentId,
    epoch: Epoch,
    pub clear_revision: Option<u64>,
    chat: Option<super::Submission>,
    topic: Option<(
        super::TopicSendRoute,
        demi_protocol::topics::TopicId,
        String,
    )>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CompactionOwner {
    Slash(ReceiptId),
    Tree(ReceiptId),
}

pub(super) struct CompactionWait {
    pub owner: CompactionOwner,
    pub observed_start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProgressOwner {
    Pane,
    Send(AgentId),
    Answer(AgentId, RequestId),
    Dialog(ProgressDialog),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProgressDialog {
    DirectorCreate,
    Remove(AgentId),
    ModelPicker(AgentId),
    ThinkingPicker(AgentId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Progress {
    pub owner: ProgressOwner,
    pub text: String,
    exit_risk: bool,
}

impl App {
    /// These operations can overlap; neither a receipt for one nor a banner
    /// changes another operation's progress.
    pub(super) fn operation_progress(&self) -> Vec<Progress> {
        let mut progress: Vec<_> = self.mutation_progress.iter().cloned().collect();
        progress.extend(
            self.compacting
                .iter()
                .filter(|(_, wait)| matches!(wait.owner, CompactionOwner::Slash(_)))
                .map(|(id, _)| Progress {
                    owner: ProgressOwner::Pane,
                    text: format!("Compacting {}…", self.agent_name(id)),
                    exit_risk: true,
                }),
        );
        if let Some(text) = self.tree_progress() {
            progress.push(Progress {
                owner: ProgressOwner::Pane,
                text,
                exit_risk: true,
            });
        }
        if let Some(action) = &self.action {
            let name = self.agent_name(&action.agent);
            let text = match action.attach_phase() {
                Some(AttachPhase::Queued) => format!("Attach to {name}: queued locally"),
                Some(AttachPhase::Waiting) => format!("Attach to {name}: waiting for turn"),
                Some(AttachPhase::Ready) => format!("Checking attach to {name}…"),
                None => format!("Checking review for {name}…"),
            };
            progress.push(Progress {
                owner: ProgressOwner::Pane,
                text,
                exit_risk: false, // Attach has its own exit inventory.
            });
        }
        progress
    }

    fn progress_for_work(&self, work: &Work) -> Option<Progress> {
        let name = |id| self.agent_name(id);
        let (owner, text) = match work {
            Work::Send(submission) => {
                let name = name(&submission.id);
                let text = match submission.mode {
                    SendMode::Auto => format!("Sending to {name}…"),
                    SendMode::Steer => format!("Steering {name}…"),
                    SendMode::FollowUp => format!("Follow-up to {name}…"),
                };
                (ProgressOwner::Send(submission.id.clone()), text)
            }
            Work::ReplyHandoff(params) => (
                ProgressOwner::Pane,
                format!(
                    "Sending a new message to {}…",
                    name(&params.target.authority.lead_id)
                ),
            ),
            Work::DismissHandoff(target) => (
                ProgressOwner::Pane,
                format!("Dismissing {}’s handoff…", name(&target.authority.lead_id)),
            ),
            Work::Respond { agent, id, .. } => {
                let text = format!("Answering {}’s request…", name(agent));
                (ProgressOwner::Answer(agent.clone(), id.clone()), text)
            }
            Work::ArtifactUnpublish(plan) => (
                ProgressOwner::Pane,
                format!("Unpublishing {}’s artifact…", name(&plan.params.creator)),
            ),
            Work::DirectorFresh { params, .. } => (
                ProgressOwner::Pane,
                format!("Starting a fresh conversation with {}…", params.name),
            ),
            Work::DirectorCreate { name, .. } => (
                ProgressOwner::Dialog(ProgressDialog::DirectorCreate),
                format!("Creating director {name}…"),
            ),
            Work::Remove { id, .. } => (
                ProgressOwner::Dialog(ProgressDialog::Remove(id.clone())),
                format!("Deleting {}…", name(id)),
            ),
            Work::DeskWrite(DeskWrite::RenameProject(params)) => (
                ProgressOwner::Pane,
                format!("Project rename · {}", name(&params.lead_id)),
            ),
            Work::DeskWrite(DeskWrite::RenameTopic(params)) => (
                ProgressOwner::Pane,
                format!("Discussion rename · {}", params.title),
            ),
            Work::DeskWrite(DeskWrite::Create(params)) => (
                ProgressOwner::Pane,
                format!("Discussion creation · {}", params.title),
            ),
            Work::Interrupt { id, .. } => {
                (ProgressOwner::Pane, format!("Interrupting {}…", name(id)))
            }
            Work::Tree(job) => (ProgressOwner::Pane, job.label()),
            Work::Dequeue(id) => (
                ProgressOwner::Pane,
                format!("Taking back queued messages for {}…", name(id)),
            ),
            Work::RecoverHeld(params) => (
                ProgressOwner::Pane,
                format!("Recovering held input for {}…", name(&params.id)),
            ),
            Work::Stop { id, mode, .. } => (
                ProgressOwner::Pane,
                format!(
                    "{} {}…",
                    if *mode == StopMode::Park {
                        "Parking"
                    } else {
                        "Killing"
                    },
                    name(id)
                ),
            ),
            Work::Resume(plan) => (
                ProgressOwner::Pane,
                format!("Resuming {}…", name(plan.id())),
            ),
            Work::Compact { id, .. } => (ProgressOwner::Pane, format!("Compacting {}…", name(id))),
            Work::Configure { id, .. } => {
                (ProgressOwner::Pane, format!("Configuring {}…", name(id)))
            }
            Work::Models {
                id, kind, cycle, ..
            } => {
                let (dialog, text) = match kind {
                    PickerKind::Model => (
                        ProgressDialog::ModelPicker(id.clone()),
                        format!("Loading scoped models for {}…", name(id)),
                    ),
                    PickerKind::Thinking => (
                        ProgressDialog::ThinkingPicker(id.clone()),
                        format!("Loading thinking levels for {}…", name(id)),
                    ),
                };
                let owner = if *cycle {
                    ProgressOwner::Pane
                } else {
                    ProgressOwner::Dialog(dialog)
                };
                (owner, text)
            }
            Work::Control { id, action, .. } => {
                let name = name(id);
                let text = match action {
                    AgentControl::SessionStats => format!("Reading session stats for {name}…"),
                    AgentControl::SetSessionName { .. } => {
                        format!("Updating {name}'s session name…")
                    }
                    AgentControl::GetSessionName => format!("Reading {name}'s session name…"),
                    AgentControl::ExportHtml { .. } => format!("Exporting {name}'s session…"),
                    AgentControl::CopyAssistantText => {
                        format!("Copying {name}'s last assistant response…")
                    }
                };
                (ProgressOwner::Pane, text)
            }
            _ => return None,
        };
        let exit_risk = !matches!(
            work,
            Work::Models { cycle: false, .. }
                | Work::Control {
                    action: AgentControl::SessionStats | AgentControl::GetSessionName,
                    ..
                }
        );
        Some(Progress {
            owner,
            text,
            exit_risk,
        })
    }

    pub(super) fn exit_pending_operation(&self) -> Option<(String, bool)> {
        let safe = super::board::safe_inline;
        if let Some(progress) = self.mutation_progress.as_ref().filter(|p| p.exit_risk) {
            return Some((safe(&progress.text), self.pending.is_some()));
        }
        // More than one detached receipt path can be active; keep this choice stable.
        self.operation_progress()
            .into_iter()
            .filter(|p| p.exit_risk)
            .map(|p| (safe(&p.text), false))
            .min()
    }

    pub(super) fn pending_submission_notice(&mut self) {
        let text = match self.mutation_progress.as_ref() {
            Some(Progress {
                owner: ProgressOwner::Send(id),
                ..
            }) => {
                format!("Not sent again; still sending to {}.", self.agent_name(id))
            }
            Some(Progress {
                owner: ProgressOwner::Answer(id, _),
                ..
            }) => {
                format!(
                    "Not submitted; still answering {}’s request.",
                    self.agent_name(id)
                )
            }
            Some(progress) => format!("Not submitted; {}", progress.text),
            None => "Another action is in progress; try again".into(),
        };
        self.notice(Severity::Warning, text);
    }

    // The queued intent, admitted RPC, or Send receipt can own the global
    // mutation slot; progress is only presentation. Compact and Tree release
    // the slot before waiting on their own exact target fences.
    pub(super) fn mutation_pending(&self) -> bool {
        self.pending.is_some()
            || self.command_lane == CommandLane::Owner
            || self.send_wait.is_some()
            || self.handoff_pending()
    }

    pub(super) fn clear_mutation_progress(&mut self) {
        self.dirty = true;
        self.mutation_progress = None;
    }

    pub(super) fn receipt_key(&mut self) -> ReceiptId {
        self.next_receipt += 1;
        ReceiptId(self.next_receipt)
    }

    pub(super) fn release_compaction(&mut self, id: &AgentId, owner: CompactionOwner) -> bool {
        if self
            .compacting
            .get(id)
            .is_some_and(|wait| wait.owner == owner)
        {
            self.compacting.remove(id);
            true
        } else {
            false
        }
    }

    pub(super) fn older_history_pending(&self) -> bool {
        self.transcript.older_due
            || self.transcript.older_fetch.is_some()
            || self.transcript.older_step.is_some()
    }

    /// The worker can service a deferred intent, even if currently busy.
    pub(super) fn command_worker_open(&self) -> bool {
        self.command_lane != CommandLane::Closed
    }

    pub(super) fn request_catalog(&mut self) -> bool {
        self.commands_due = self.command_worker_open() && self.live_composer_address().is_some();
        self.commands_due
    }

    pub(super) fn slash_catalog_error(&self, id: &AgentId) -> Option<&str> {
        if !self.command_worker_open() {
            Some("Host worker unavailable")
        } else {
            self.command_errors.get(id).map(String::as_str)
        }
    }

    pub(super) fn slash_submission_not_attempted(&mut self, reason: &str) {
        self.notice(
            Severity::Error,
            format!("Slash submission not attempted: {reason}; draft retained"),
        );
    }

    fn has_unloaded_catalog_popup(&self, id: &AgentId) -> bool {
        self.focus == Focus::Input
            && self
                .live_composer_address()
                .is_some_and(|scope| scope.writer() == Some(id))
            && self.editor.is_inserting()
            && !self.commands.contains_key(id)
            && self
                .editor
                .text()
                .strip_prefix('/')
                .is_some_and(|body| !body.chars().any(char::is_whitespace))
    }
    pub(super) fn apply_snapshot(&mut self, result: Result<Snapshot, String>) {
        match result {
            Ok(mut snapshot) => {
                let before = self.registry_address();
                self.apply_attachment_generation(snapshot.attachment_generation.take());
                self.fresh.available = snapshot.director_fresh_available;
                self.direct.quiet_supported = snapshot.quiet_handback_available;
                self.direct.quiet_take_supported = snapshot.quiet_take_available;
                self.direct.live_supported =
                    snapshot.project_authority_available && snapshot.live_handoff_available;
                self.direct_snapshot(snapshot.project_authority_available);
                self.set_director_topics_available(snapshot.director_topics_available);
                self.set_lightweight_projects_available(snapshot.lightweight_projects_available);
                self.set_project_files_available(snapshot.project_attachments);
                self.set_project_launch_options_available(
                    snapshot.project_launch_options_available,
                );
                self.set_project_repository_available(snapshot.project_repository_available);
                self.set_project_mcp_available(snapshot.project_mcp_available);
                // Keep the established baseline out of the replacement/replay
                // window, then account for the final request set once.
                let known_requests = self.inbox.known_requests.take();
                snapshot
                    .requests
                    .retain(|r| !self.inbox_request_retired(&r.id));
                snapshot.requests.sort_by_key(|r| r.created_at);
                self.dirty |= self.agents != snapshot.agents
                    || self.inbox.requests != snapshot.requests
                    || self.primary_director_id != snapshot.primary_director_id;
                let first_snapshot = !self.authoritative_snapshot_received;
                let was_focused_primary =
                    self.selected.as_ref() == self.primary_director_id.as_ref();
                self.primary_director_id = snapshot.primary_director_id;
                self.authoritative_snapshot_received = true;
                if (first_snapshot || self.selected.is_none() || was_focused_primary)
                    && let Some(primary) = self.primary_director_id.as_ref()
                    && snapshot.agents.iter().any(|row| &row.id == primary)
                {
                    self.selected = Some(primary.clone());
                }
                for row in &mut snapshot.agents {
                    // A commit Row can reach the subscription just after the
                    // snapshot call read the old generation. Never regress.
                    if let Some(current) = self
                        .agents
                        .iter()
                        .find(|old| old.id == row.id && row_generation(old) > row_generation(row))
                    {
                        *row = current.clone();
                    }
                    self.observe_compaction_start(&row.id, row.status);
                }
                self.agents = snapshot.agents;
                self.inbox.bell_enabled = snapshot.notification_settings.bell;
                for (id, generation) in self
                    .agents
                    .iter()
                    .filter_map(|row| {
                        row.conversation
                            .map(|epoch| (row.id.clone(), epoch.generation))
                    })
                    .collect::<Vec<_>>()
                {
                    self.observe_conversation_epoch(&id, generation);
                }
                self.inbox.requests = snapshot.requests;
                self.agents_changed(before, false);
                self.clamp_inbox();
                self.link.snapshot_inflight = false;
                self.observe_attachment_context();
                for notification in std::mem::take(&mut self.link.snapshot_notifications) {
                    self.notify(notification);
                }
                self.inbox.known_requests = known_requests;
                self.note_requests(true);
                if let Some(root) = self.desk_root() {
                    self.refresh_desk_updates(&root);
                }
            }
            Err(error) => {
                self.link.snapshot_inflight = false;
                self.link.snapshot_notifications.clear();
                self.lost(disconnected_status(error));
            }
        }
    }

    /// The subscription is gone: subscribe again from the last cursor.
    pub(super) fn lost(&mut self, status: String) {
        self.tty.alerts.disconnect();
        self.invalidate_fresh_review();
        self.direct_disconnected();
        self.invalidate_handoff_review();
        self.project_launch_disconnected();
        self.invalidate_artifacts();
        self.dismiss_panel();
        self.cancel_chat_intent();
        self.refresh_chat();
        self.link.feed = None;
        self.drop_input_reporter();
        if self.link.state != Link::Subscribing {
            self.link.state = Link::Down(Instant::now() + RECONNECT);
        }
        self.link.lists_due = false;
        self.dirty |= self.link.connected || self.link.problem.as_ref() != Some(&status);
        self.link.connected = false;
        self.link.problem = Some(status);
        self.observe_attachment_context();
        self.refresh_confirmation();
    }

    fn registry_address(&self) -> Option<RegistryAddress> {
        let id = self.selected.as_ref()?;
        let row = self.agents.iter().find(|row| &row.id == id)?;
        let director = self.director_root_for(id);
        let lead = director
            .as_ref()
            .and_then(|root| self.project_lead_for(root, id));
        Some(RegistryAddress {
            id: id.clone(),
            parent: row.parent_id.clone(),
            role: row.role,
            workspace: row.workspace_id.clone(),
            director,
            lead,
            topic: self.topic_id().cloned(),
        })
    }

    /// A live registry repair is not intent to edit or send to its fallback.
    /// Move the old editor through the normal scope-aware draft swap, but
    /// invalidate proofs and disarm every return path before revealing it.
    fn disarm_registry_retarget(&mut self) {
        self.invalidate_artifacts();
        let previous_focus = self.focus;
        self.dismiss_project_desk();
        if matches!(previous_focus, Focus::Inbox | Focus::Board) {
            self.focus = previous_focus;
        }
        if self.focus == Focus::Input {
            self.focus = Focus::Transcript;
        }
        if self.prior_focus == Focus::Input {
            self.prior_focus = Focus::Transcript;
        }
        self.editor.finish_edit();
        self.dismiss_panel();
        self.dismiss_pickers();
        self.popup.deferred_slash = None;
        self.reset_popup_choice();
        self.help = false;
        self.clear_leader();
        self.cancel_chat_picker();
        self.chat_header.detail = None;
        self.chat_header.clear_buttons();
        self.cancel_chat_intent();
        self.direct_clear_composer_paint();
        self.hit_rects = Default::default();
        self.composer_chrome = Default::default();
        self.transcript_drag = None;
        if let Some(confirm) = &mut self.quit_confirmation {
            confirm.clear_hits();
        }
        self.dirty = true;
    }

    fn agents_changed(&mut self, before: Option<RegistryAddress>, wait_for_primary: bool) {
        let existing: HashSet<AgentId> = self.agents.iter().map(|agent| agent.id.clone()).collect();
        if self
            .inbox
            .awaiting_custom_step
            .as_ref()
            .is_some_and(|(agent, _)| !existing.contains(agent))
        {
            self.end_custom_answer_wait();
        }
        self.root_selection
            .retain(|root, selected| existing.contains(root) && existing.contains(selected));
        self.transcript_context
            .retain(|(agent, _), _| existing.contains(agent));
        self.last_chat_presentation
            .retain(|agent, _| existing.contains(agent));
        if self
            .pending_root_focus
            .as_ref()
            .is_some_and(|pending| existing.contains(pending))
        {
            self.pending_root_focus = None;
        }
        let selected_pending_root = self
            .pending_root_focus
            .as_ref()
            .is_some_and(|root| self.selected.as_ref() == Some(root));
        if !wait_for_primary
            && self
                .selected
                .as_ref()
                .is_none_or(|id| !existing.contains(id))
            && !selected_pending_root
        {
            self.selected = self
                .primary_director_id
                .as_ref()
                .and_then(|primary| self.agents.iter().find(|row| &row.id == primary))
                .or_else(|| self.agents.iter().find(|row| row.role == Role::Director))
                .or_else(|| self.agents.first())
                .map(|row| row.id.clone());
        }
        if before != self.registry_address()
            || self.editor_agent != self.selected
            || self.bound_topic() != self.topic_id()
        {
            self.disarm_registry_retarget();
        }
        self.sync_editor_agent();
        self.commands.retain(|id, _| existing.contains(id));
        self.command_errors.retain(|id, _| existing.contains(id));
        self.project_history_gaps.retain(|id| existing.contains(id));
        self.chat_tree_changed();
        if self.focus == Focus::Board
            && self
                .board
                .parent()
                .is_some_and(|parent| !self.agents.iter().any(|agent| &agent.id == parent))
        {
            self.board.close();
            self.focus = Focus::Transcript;
            self.notice(Severity::Warning, "Board parent is no longer registered");
        }
        self.check_artifacts_topology();
    }

    /// Rings for open questions not seen before. The first list only marks
    /// what is already open; pushes before it don't count.
    fn note_requests(&mut self, from_list: bool) {
        if self.inbox.known_requests.is_none() && !from_list {
            return;
        }
        let ids: HashSet<RequestId> = self.inbox.requests.iter().map(|r| r.id.clone()).collect();
        if let Some(known) = &self.inbox.known_requests {
            let new_agents: Vec<AgentId> = self
                .inbox
                .requests
                .iter()
                .filter(|request| !known.contains(&request.id))
                .map(|request| request.agent_id.clone())
                .collect();
            for agent in new_agents {
                self.inbox.bell |= self.should_ring_for(&agent);
            }
        }
        self.inbox.known_requests = Some(ids);
    }

    fn epoch(&self, id: &AgentId) -> Epoch {
        Epoch {
            id: id.clone(),
            generation: self.conversation_generation(id),
        }
    }

    fn tracked_conversation(&self, epoch: &Epoch) -> bool {
        epoch.generation > 0
            || self
                .agent_telemetry(&epoch.id)
                .is_some_and(|row| row.conversation.is_some())
    }

    fn epoch_current(&self, bound: &Epoch) -> bool {
        self.conversation_generation(&bound.id) == bound.generation
            && self.conversation_row_current(&bound.id)
    }

    // Scope only conversation-dependent commands. Project metadata, owner
    // decisions and acknowledgments do not change identity with Pi's writer.
    fn work_epoch(&self, work: &Work) -> Option<Epoch> {
        let id = match work {
            Work::Send(submission) => &submission.id,
            Work::Commands(id)
            | Work::Interrupt { id, .. }
            | Work::Dequeue(id)
            | Work::Stop { id, .. }
            | Work::Compact { id, .. }
            | Work::Configure { id, .. }
            | Work::Models { id, .. }
            | Work::Control { id, .. }
            | Work::OpenPanel { id, .. }
            | Work::Hydrate { id, .. } => id,
            Work::Panel { call, .. } => &call.agent_id,
            Work::Resume(plan) => plan.id(),
            Work::Tree(job) => &job.root,
            Work::SetChatBlockSeen(params) => &params.id,
            Work::SetChatPresentation(params) => &params.id,
            Work::DeskRead(super::DeskRead::Topics(scope)) => &scope.director_id,
            Work::DeskRead(super::DeskRead::History(params)) => &params.scope.director_id,
            Work::DeskRead(super::DeskRead::DirectorTopics(params)) => &params.director_id,
            Work::DeskRead(super::DeskRead::DirectorHistory(params)) => &params.director_id,
            _ => return None,
        };
        Some(self.epoch(id))
    }

    pub(super) fn invalidate_conversation_caches(&mut self, id: &AgentId) {
        self.transcript_context.retain(|(agent, _), _| agent != id);
        self.last_chat_presentation.remove(id);
        self.commands.remove(id);
        self.command_errors.remove(id);
        self.popup.deferred_slash.take_if(|draft| &draft.id == id);
        self.history.remove(id);
        self.compacting.remove(id);
        self.invalidate_outbox_review(id);
        self.invalidate_discussion_epoch(id);
        // Commit requires no open requests in the old writer. Its queued
        // Close events cannot now be applied to the new epoch.
        if self
            .agent_telemetry(id)
            .is_some_and(|row| row.open_requests == 0)
        {
            self.inbox
                .requests
                .retain(|request| &request.agent_id != id);
            self.clamp_inbox();
        }
        if self
            .history_pos
            .as_ref()
            .is_some_and(|(agent, _)| agent == id)
        {
            self.history_pos = None;
        }
        if self.selected.as_ref() == Some(id) {
            self.dismiss_panel();
            self.dismiss_pickers();
            self.reset_popup_choice();
            self.chat_header.detail = None;
            self.direct_clear_composer_paint();
            self.work_echo = Default::default();
            self.hit_rects = Default::default();
            self.composer_chrome = Default::default();
            self.invalidate_chat_paint();
            self.request_catalog();
        }
        if self.transcript.agent.as_ref() == Some(id) {
            self.reset_transcript();
            self.transcript.agent = Some(id.clone());
            self.reset_chat();
            self.transcript.hydrate_due = self.link.state == Link::Up;
        }
        self.observe_fresh_review();
        self.dirty = true;
    }

    fn reset_transcript(&mut self) {
        self.transcript_drag = None;
        self.copied_until = None;
        self.transcript.view = TranscriptView::default();
        self.transcript.view.graphics = self.transcript.kitty;
        self.transcript.agent = None;
        self.transcript.model = Transcript::default();
        self.transcript.changed_entries.clear();
        self.transcript.model_changed = false;
        self.transcript.hydration = Hydration::Loading(Vec::new());
        self.transcript.hydrate_due = false;
        self.transcript.older = None;
        self.transcript.older_due = false;
        self.transcript.older_fetch = None;
        self.transcript.older_step = None;
        self.transcript.history_gap = false;
        self.transcript.previous_max = 0;
        self.transcript.restore_follow_bottom = None;
        self.transcript.restore_anchor = None;
        self.dirty = true;
    }

    /// Fetch the newest page again; events meanwhile wait for it.
    pub(super) fn rehydrate(&mut self) {
        self.save_chat_context();
        self.cancel_chat_intent();
        self.project_layout_only();
        self.refresh_chat();
        self.transcript.hydration = Hydration::Loading(Vec::new());
        self.transcript.hydrate_due = true;
        self.transcript.older_due = false;
        self.transcript.older_fetch = None;
    }

    /// Where to resume the focused agent's events after a reconnect.
    pub(super) fn since(&self) -> BTreeMap<AgentId, Cursor> {
        let zero = Cursor {
            launch: 0,
            seq: 0,
            idx: 0,
        };
        match (&self.transcript.agent, &self.transcript.hydration) {
            (Some(id), Hydration::Ready(cursor)) => {
                BTreeMap::from([(id.clone(), cursor.unwrap_or(zero))])
            }
            _ => BTreeMap::new(),
        }
    }

    /// False when the bounded batch might have left queued notifications.
    pub(super) fn drain_feed(&mut self) -> bool {
        let mut ended = None;
        let mut any = false;
        let mut caught_up = true;
        if let Some(feed) = &self.link.feed {
            let mut notes = Vec::new();
            while notes.len() < NOTES_PER_TURN {
                match feed.try_recv() {
                    Ok(Feed::Note(n)) => notes.push(n),
                    Ok(Feed::Closed(e)) => {
                        ended = Some(disconnected_status(e));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ended = Some("Disconnected; reconnecting…".into());
                        break;
                    }
                }
            }
            any = !notes.is_empty();
            caught_up = notes.len() < NOTES_PER_TURN;
            for n in notes {
                if n == Notification::Lagged {
                    // Not a lost daemon: resubscribe at once.
                    self.tty.alerts.disconnect();
                    self.invalidate_artifacts();
                    self.invalidate_fresh_review();
                    self.invalidate_handoff_review();
                    self.cancel_chat_intent();
                    self.refresh_chat();
                    self.link.feed = None;
                    self.drop_input_reporter();
                    self.link.state = Link::Down(Instant::now());
                    self.link.lists_due = true; // refuse registry-backed reviews until resnapshot
                    self.observe_attachment_context();
                    self.dirty = true; // clear stale footer activity before resubscribing
                    break;
                }
                self.notify(n);
            }
        }
        if any {
            self.note_requests(false);
        }
        if let Some(status) = ended {
            self.lost(status);
        }
        if !caught_up {
            self.invalidate_artifacts();
        }
        caught_up
    }

    fn observe_compaction_start(&mut self, id: &AgentId, status: RunStatus) {
        if status == RunStatus::Compacting
            && let Some(wait) = self.compacting.get_mut(id)
        {
            wait.observed_start = true;
        }
    }

    pub(super) fn notify(&mut self, n: Notification) {
        if self.link.snapshot_inflight {
            self.link.snapshot_notifications.push(n);
            return;
        }
        let attachment_context_may_change = matches!(
            &n,
            Notification::Row(_)
                | Notification::RowRemoved(_)
                | Notification::Event(EventEnvelope {
                    event: AgentEvent::InteractionOpen(_) | AgentEvent::InteractionClose { .. },
                    ..
                })
        );
        match n {
            Notification::Event(e) => self.event(e),
            Notification::Row(row) => {
                let generation = row_generation(&row);
                let id = row.id.clone();
                if generation < self.conversation_generation(&id) {
                    return;
                }
                self.observe_compaction_start(&row.id, row.status);
                if row.status == RunStatus::Idle
                    && self
                        .active_topic()
                        .is_some_and(|topic| topic.director == row.id)
                {
                    self.refresh_active_topic(false);
                }
                if self.transcript.agent.as_ref() == Some(&row.id) {
                    self.refresh_chat();
                }
                // Settlement and checkpoint changes invalidate Updates via
                // row notifications, even when the row itself is identical.
                let update_root = match row.role {
                    Role::Director if row.parent_id.is_none() => Some(&row.id),
                    Role::Worker => row.parent_id.as_ref(),
                    _ => None,
                };
                if let Some(root) = update_root
                    && self.desk_root().as_ref() == Some(root)
                {
                    self.refresh_desk_updates(root);
                    if root == &row.id && (self.desk_is_open() || self.active_topic().is_some()) {
                        self.load_director_topics(root);
                    }
                }
                if self
                    .agents
                    .iter()
                    .any(|old| old.id == row.id && *old == row)
                {
                    return;
                }
                let primary_demoted = self.primary_director_id.as_ref() == Some(&row.id)
                    && (row.role != Role::Director || row.parent_id.is_some())
                    && self.agents.iter().any(|previous| {
                        previous.id == row.id
                            && previous.role == Role::Director
                            && previous.parent_id.is_none()
                    });
                let deselect_demoted_primary =
                    primary_demoted && self.selected.as_ref() == Some(&row.id);
                let before = self.registry_address();
                match self.agents.iter_mut().find(|r| r.id == row.id) {
                    Some(old) => *old = row,
                    None => self.agents.push(row),
                }
                self.observe_conversation_epoch(&id, generation);
                self.observe_fresh_review();
                if primary_demoted {
                    self.link.lists_due = true;
                    if deselect_demoted_primary {
                        // Wait for the snapshot to identify the new primary.
                        self.selected = None;
                    }
                }
                self.agents_changed(before, deselect_demoted_primary);
                self.clamp_handoffs();
                self.dirty = true;
            }
            Notification::RowRemoved(p) => {
                let before = self.registry_address();
                if self.selected.as_ref() == Some(&p.id) {
                    self.selected = self.director_root_for(&p.id).filter(|root| root != &p.id);
                }
                self.agents.retain(|r| r.id != p.id);
                self.inbox.requests.retain(|r| r.agent_id != p.id);
                self.agents_changed(before, false);
                self.clamp_inbox();
                self.dirty = true;
            }
            Notification::Resync(p) => {
                self.note_project_gap(&p.id);
                if let Some(root) = self.desk_root() {
                    self.refresh_desk_updates(&root);
                }
                if self.transcript.agent.as_ref() == Some(&p.id) {
                    self.notice(
                        Severity::Warning,
                        "Event history unavailable; refreshing transcript…",
                    );
                    self.dirty = true;
                    self.rehydrate();
                }
            }
            // Bridge-only pushes; the TUI never subscribes to them.
            Notification::Lagged
            | Notification::BridgeClaim(_)
            | Notification::BridgeModelScope(_)
            | Notification::BridgePanel(_)
            | Notification::TuiAlert(_) => {}
        }
        if attachment_context_may_change {
            self.observe_attachment_context();
        }
        self.observe_dashboard(Instant::now());
    }

    pub(super) fn event(&mut self, e: EventEnvelope) {
        if !self.conversation_row_current(&e.agent_id)
            || self
                .agent_telemetry(&e.agent_id)
                .and_then(|row| row.conversation)
                .is_some_and(|epoch| e.cursor.launch < epoch.first_launch)
        {
            return;
        }
        match &e.event {
            AgentEvent::Status { status, .. }
                if !status.is_starting_or_mid_turn()
                    && self
                        .inbox
                        .awaiting_custom_step
                        .as_ref()
                        .is_some_and(|(agent, _)| *agent == e.agent_id) =>
            {
                self.end_custom_answer_wait();
            }
            AgentEvent::InteractionOpen(req)
                if !self.inbox_request_retired(&req.id)
                    && !self.inbox.requests.iter().any(|r| r.id == req.id) =>
            {
                let at = self
                    .inbox
                    .requests
                    .partition_point(|r| r.created_at <= req.created_at);
                self.inbox.requests.insert(at, req.clone());
                self.invalidate_desk_paint();
                self.clamp_inbox();
                self.dirty = true;
            }
            AgentEvent::InteractionClose {
                request_id,
                outcome,
            } => {
                self.close_inbox_request(&e.agent_id, request_id, *outcome);
            }
            _ => {}
        }
        if self.transcript.agent.as_ref() != Some(&e.agent_id) {
            return;
        }
        match &mut self.transcript.hydration {
            Hydration::Loading(buffer) => buffer.push(e),
            Hydration::Ready(cursor) => {
                if cursor.is_some_and(|c| e.cursor <= c) {
                    return;
                }
                *cursor = Some(e.cursor);
                self.apply_event(e);
            }
        }
    }

    /// One new event for the focused transcript (already deduplicated).
    fn apply_event(&mut self, e: EventEnvelope) {
        match e.event {
            AgentEvent::Update(u) => {
                self.transcript
                    .changed_entries
                    .extend(self.transcript.model.apply(e.at, &u));
                self.transcript.model_changed = true;
                self.project_layout_only();
            }
            AgentEvent::Hydrated => self.rehydrate(),
            _ => {}
        }
    }

    fn page_current(&self, before: Option<TranscriptPosition>) -> bool {
        match (&self.transcript.hydration, before) {
            (Hydration::Ready(_), Some(_)) => self.transcript.older == before,
            // Another resync arrived after the newest-page request began.
            (Hydration::Loading(_), None) => !self.transcript.hydrate_due,
            _ => false,
        }
    }

    pub(super) fn hydrated(&mut self, before: Option<TranscriptPosition>, page: TranscriptPage) {
        if let Some(id) = self.transcript.agent.clone() {
            let generation = self.conversation_generation(&id);
            if page.conversation_generation > generation {
                self.observe_conversation_epoch(&id, page.conversation_generation);
                return;
            }
            if page.conversation_generation < generation || !self.conversation_row_current(&id) {
                // Ask for the current epoch, never advance a stale cursor.
                if before.is_none() {
                    self.transcript.hydrate_due = true;
                }
                return;
            }
            let past_boundary = self
                .agent_telemetry(&id)
                .and_then(|row| row.conversation)
                .is_some_and(|epoch| {
                    page.transcript
                        .cursor
                        .is_some_and(|cursor| cursor.launch < epoch.first_launch)
                        || page
                            .before
                            .is_some_and(|position| position.launch < epoch.first_launch)
                });
            if past_boundary {
                self.notice(
                    Severity::Warning,
                    "Transcript page crossed the conversation boundary · not shown",
                );
                return;
            }
        }
        if !self.page_current(before) {
            return;
        }
        let unavailable = (!page.unavailable_launches.is_empty()).then(|| {
            format!(
                "History incomplete for launches {:?} (missing or incomplete logs)",
                page.unavailable_launches
            )
        });
        if let Some(requested) = before {
            self.transcript.history_gap |= unavailable.is_some();
            if unavailable.is_some()
                && let Some(id) = self.transcript.agent.clone()
            {
                self.note_project_gap(&id);
            }
            self.check_older_step();
            let backward = self.transcript.older_step.take().is_some();
            // Coverage is reported per launch. The pager may also report
            // newer launches it inspected or an older gap from its lookahead.
            // Neither interrupts a step within this returned interval.
            let step_gap = page.unavailable_launches.iter().any(|&launch| {
                launch <= requested.launch && page.before.is_none_or(|next| launch >= next.launch)
            });
            if page.before.is_some_and(|next| {
                (next.launch, next.index) >= (requested.launch, requested.index)
            }) {
                self.notice(Severity::Warning, "Older history did not advance");
                return;
            }
            let added = page.transcript.entries.len();
            let width = self
                .transcript
                .view
                .layout_width()
                .unwrap_or(usize::from(self.hit_rects.transcript_inner.width));
            self.transcript.view.prepare(width);
            let anchor = self.transcript.view.scroll_anchor();
            self.transcript.model.prepend(page.transcript.entries);
            self.transcript.older = page.before;
            let shifted = |i: u64| if i < 1 << 63 { i + added as u64 } else { i };
            self.transcript.view.expanded = self
                .transcript
                .view
                .expanded
                .iter()
                .copied()
                .map(shifted)
                .collect();
            self.transcript.view.focused = self.transcript.view.focused.map(shifted);
            if added == 0 {
                self.transcript.sync_entries();
            } else {
                // Positional item IDs have shifted; discard the old projection.
                self.transcript.reset_entries();
            }
            self.rebuild_chat_keys();
            self.transcript.view.prepare(width);
            if let Some(anchor) = anchor {
                let (id, offset) = anchor.parts();
                self.transcript
                    .view
                    .restore_anchor(demi_render::view::ScrollAnchor::from_parts(
                        shifted(id),
                        offset,
                    ));
            }
            self.transcript.restore_follow_bottom = Some(false);
            self.project_layout_only();
            if backward && !step_gap {
                self.continue_older_step(added);
            }
            // Keep general gap chrome, but don't add a second banner that
            // reflows an ongoing step for a gap outside this interval.
            if let Some(gap) = unavailable.filter(|_| !backward || step_gap) {
                self.notice(Severity::Warning, gap);
            } else if self.transcript.older.is_none() && !self.transcript.history_gap {
                self.notice(Severity::Info, "Start of history");
            }
            self.dirty = true;
            return;
        }
        let Hydration::Loading(buffer) = &mut self.transcript.hydration else {
            return;
        };
        let buffer = std::mem::take(buffer);
        self.transcript.previous_max = 0;
        // Restore this conversation's colors before the first layout. A
        // repeat refresh before paint can have a live view but no saved
        // viewport; switching agents or generations already clears the view.
        let colors = self
            .transcript
            .agent
            .as_ref()
            .and_then(|id| {
                self.transcript_context
                    .get(&(id.clone(), self.chat.all_activity))
            })
            .map_or(self.transcript.view.sender_colors(), |context| {
                &context.sender_colors
            });
        self.transcript.view = TranscriptView::with_sender_colors(colors);
        self.transcript.view.graphics = self.transcript.kitty;
        self.transcript.restore_follow_bottom = None;
        self.transcript.model = Transcript::from_entries(page.transcript.entries);
        self.transcript.reset_entries();
        self.transcript.older = page.before;
        self.transcript.history_gap = unavailable.is_some();
        self.transcript.hydration = Hydration::Ready(page.transcript.cursor);
        self.transcript.model_changed = true;
        for e in buffer {
            self.event(e);
        }
        self.rebuild_chat_keys();
        self.restore_chat_context(self.chat_all_activity());
        self.refresh_chat();
        if let Some(notice) = unavailable {
            if let Some(id) = self.transcript.agent.clone() {
                self.note_project_gap(&id);
            }
            self.notice(Severity::Warning, notice);
        }
    }

    pub(super) fn queue(&mut self, mut work: Work) -> bool {
        if self.mutation_pending() {
            self.pending_submission_notice();
            return false;
        }
        let epoch = self.work_epoch(&work);
        if epoch.as_ref().is_some_and(|epoch| {
            !self.epoch_current(epoch)
                || (self.tracked_conversation(epoch) && !self.telemetry_current())
        }) {
            self.notice(
                Severity::Warning,
                "Conversation is refreshing · action not attempted",
            );
            return false;
        }
        if let Work::Send(submission) = &work {
            if let Some(reason) = self.attachment_send_block(submission) {
                self.send_failure_notice(&submission.id, Severity::Warning, reason);
                return false;
            }
            if submission.topic.is_none() && self.block_attachment_check(&submission.id) {
                return false;
            }
        }
        if let Work::Send(submission) = &mut work
            && submission.topic.is_none()
        {
            if submission.held_review.is_some() {
                // The reviewed submission already passed the painted composer
                // fence; the outbox (not the composer) owned the last frame.
                if !self.direct_valid_send_fence(submission) {
                    self.notice(Severity::Warning, "Project authority changed; draft kept");
                    return false;
                }
            } else {
                let Some(current) = self.direct_send_fence(&submission.id) else {
                    return false;
                };
                if submission.authority_checked && submission.authority != current {
                    self.notice(Severity::Warning, "Project authority changed; draft kept");
                    return false;
                }
                submission.authority = current;
                submission.authority_checked = true;
            }
            if !self.review_chat_send(submission) {
                return false;
            }
        }
        let observed_compacting = |id: &AgentId| {
            self.agents
                .iter()
                .any(|row| &row.id == id && row.status == RunStatus::Compacting)
        };
        match &work {
            Work::Tree(_) if self.tree_run.is_some() => {
                self.notice(Severity::Info, "A Tree operation is still in progress");
                return false;
            }
            // A cleared queue receipt can restore the submitted text before a
            // concurrent Send's receipt consumes its draft. Serialize only
            // same-agent input and queue operations for Tree interrupt.
            Work::Send(submission) if self.tree_interrupt_pending(&submission.id) => {
                self.notice(
                    Severity::Info,
                    "Wait for this agent's interrupt receipt, then send; draft kept",
                );
                return false;
            }
            Work::Dequeue(id)
            | Work::RecoverHeld(demi_protocol::project::ProjectRecoverHeldParams { id, .. })
                if self.has_attachment_refs(id) || self.attachment_check_exists(id) =>
            {
                self.notice(
                    Severity::Warning,
                    "Take-back cannot merge into an attachment draft; nothing taken back",
                );
                return false;
            }
            Work::Interrupt { id, .. }
            | Work::Dequeue(id)
            | Work::RecoverHeld(demi_protocol::project::ProjectRecoverHeldParams { id, .. })
                if self.tree_interrupt_pending(id) =>
            {
                self.notice(
                    Severity::Info,
                    "This agent's interrupt receipt is still pending",
                );
                return false;
            }
            Work::Compact { id, .. }
                if self.compacting.contains_key(id) || observed_compacting(id) =>
            {
                self.notice(
                    Severity::Info,
                    format!("Compaction already in progress for {}", self.agent_name(id)),
                );
                return false;
            }
            // Send and Compact use independent connections. Don't let an
            // immediate Send overtake an unobserved /compact.
            Work::Send(submission)
                if self
                    .compacting
                    .get(&submission.id)
                    .is_some_and(|wait| !wait.observed_start) =>
            {
                self.notice(
                    Severity::Info,
                    "Wait for compaction to start or finish, then send; draft kept",
                );
                return false;
            }
            _ => {}
        }
        self.mutation_progress = self.progress_for_work(&work);
        let slash_draft = match &work {
            Work::Compact { id, revision, .. }
            | Work::Control { id, revision, .. }
            | Work::Configure {
                id,
                revision: Some(revision),
                ..
            } => Some((id, *revision)),
            _ => None,
        };
        if let Some((id, revision)) = slash_draft {
            // Session controls consume at admission. Chat prompts always
            // keep their exact draft until a matching Send receipt.
            if let Some(super::desk::DraftScope::Topic(writer, topic)) =
                self.live_composer_address()
                && &writer == id
                && self.bound_topic() == Some(&topic)
            {
                self.clear_topic_draft_after_send(&topic, revision);
            } else {
                self.clear_sent_draft(id, revision);
            }
            self.popup.picker = None;
            self.reset_popup_choice();
            self.dirty = true;
        }
        self.copies.assistant_requested = matches!(
            &work,
            Work::Control {
                action: AgentControl::CopyAssistantText,
                ..
            }
        );
        self.pending = Some(work);
        self.pending_epoch = epoch;
        self.dirty = true;
        true
    }

    pub(super) fn queue_lifecycle(&mut self, work: Work, status: String) {
        let use_status = !matches!(&work, Work::Control { .. } | Work::Resume(_));
        if self.queue(work)
            && use_status
            && let Some(progress) = self.mutation_progress.as_mut()
        {
            progress.text = status;
        }
    }

    pub(super) fn pump(&mut self, worker: &Worker) -> Option<Foreground> {
        self.sync_editor_agent();
        self.refresh_listings();
        self.check_panel_target();
        self.check_artifacts_target();
        if let Some(foreground) = self.action_event() {
            return Some(foreground);
        }
        match worker.replies.try_recv() {
            Ok(reply) => self.complete(reply),
            Err(TryRecvError::Disconnected) if self.command_worker_open() => {
                self.command_worker_closed();
            }
            Err(_) => {}
        }
        if self.telemetry_current()
            && let Some(receipt) = self.deferred_send_receipt.take()
        {
            self.complete_receipt(receipt);
        }
        if let Ok(receipt) = worker.receipts.try_recv() {
            self.drain_feed();
            self.complete_receipt(receipt);
        }
        self.try_open_created_project();
        if self.transcript.agent != self.selected {
            self.save_chat_context();
            self.reset_transcript();
            self.transcript.agent = self.selected.clone();
            self.reset_chat();
            self.transcript.hydrate_due = self.selected.is_some() && self.link.state == Link::Up;
        }
        self.check_older_step();
        if matches!(
            self.command_lane,
            CommandLane::Background | CommandLane::Owner
        ) {
            return None;
        }
        let pending_command = self.pending.is_some();
        let work = if let Some(work) = self.pending.take() {
            Some(work)
        } else if !self.mutation_pending()
            && let Some(action) = self.action.as_mut().and_then(|a| a.request.take())
        {
            Some(Work::Action(action))
        } else if !self.command_worker_open() {
            None
        } else if let Some(dialog) = self.director_create.as_mut()
            && std::mem::take(&mut dialog.repo_due)
            && let Some(generation) = dialog.repo_request
        {
            Some(Work::DirectorRepos(generation))
        } else if self.focus == Focus::Artifacts
            && let Some(work) = self.artifacts.take_due()
        {
            Some(work)
        } else if let Some((generation, request)) = self.board.take_due() {
            Some(Work::BoardRead {
                generation,
                request,
            })
        } else if matches!(self.link.state, Link::Down(at) if Instant::now() >= at) {
            self.link.state = Link::Subscribing;
            Some(Work::Subscribe(self.since()))
        } else if self.link.state != Link::Up {
            None
        } else if std::mem::take(&mut self.link.lists_due) {
            Some(Work::Snapshot)
        } else if let Some(work) = self.project_create_status_work() {
            Some(work)
        } else if let Some(work) = self.project_launch_options_work() {
            Some(work)
        } else if let Some(work) = self.take_direct_read() {
            Some(work)
        } else if !self.mutation_pending()
            && let Some(work) = self.panel_work()
        {
            Some(work)
        } else if self.commands_due
            && !self.panels.active()
            && let Some(id) = self
                .live_composer_address()
                .and_then(|scope| scope.writer().cloned())
        {
            self.commands_due = false;
            self.dirty |= self.command_errors.remove(&id).is_some();
            Some(Work::Commands(id))
        } else if self.transcript.hydrate_due
            && self
                .selected
                .as_ref()
                .is_some_and(|id| self.conversation_row_current(id))
        {
            self.transcript.hydrate_due = false;
            self.selected.clone().map(|id| Work::Hydrate {
                id,
                visit: self.chat.visit,
                before: None,
            })
        } else if (std::mem::take(&mut self.transcript.older_due)
            || self.transcript.older_step.is_some())
            && self.transcript.older.is_some()
        {
            self.selected.clone().map(|id| Work::Hydrate {
                id,
                visit: self.chat.visit,
                before: self.transcript.older,
            })
        } else if !self.mutation_pending() {
            // This lane also writes presentation and folds; don't
            // stage those effects while a Send holds the mutation slot.
            self.chat_work().or_else(|| self.desk_work())
        } else {
            None
        };
        if let Some(work) = work {
            // A queued owner action was addressed to the epoch that painted
            // the intent, not whichever writer now belongs to that agent ID.
            let epoch = if pending_command {
                self.pending_epoch.take()
            } else {
                self.work_epoch(&work)
            };
            if let Some(bound) = &epoch {
                let tracked = self.tracked_conversation(bound);
                let current =
                    !tracked || !pending_command || (self.drain_feed() && self.telemetry_current());
                if !current || !self.epoch_current(bound) {
                    if pending_command {
                        // Discard the review along with its never-sent work.
                        self.take_queued_agent_plan(&work);
                        self.clear_mutation_progress();
                        if matches!(&work, Work::Send(send) if send.attachments.is_some()) {
                            self.send_failure_notice(&bound.id, Severity::Warning,
                                "Conversation changed · files not sent; review the draft before sending");
                        } else {
                            self.notice(
                                Severity::Warning,
                                "Conversation changed · action not attempted",
                            );
                        }
                    }
                    return None;
                }
            }
            if !self.allow_reviewed_dispatch(&work) {
                return None;
            }
            if let Work::DirectorFresh { params, revision } = &work
                && (!self.drain_feed() || !self.fresh_context_current(params, *revision))
            {
                self.clear_mutation_progress();
                self.notice(
                    Severity::Warning,
                    "Director context changed · fresh conversation not started",
                );
                return None;
            }
            let work = self.dispatch_receipt(worker, work, epoch.as_ref())?;
            let snapshot = matches!(&work, Work::Snapshot);
            let action = matches!(&work, Work::Action(_));
            let recovery = match &work {
                Work::RecoverHeld(params) => Some(params.clone()),
                _ => None,
            };
            let older = match &work {
                Work::Hydrate { before, .. } => *before,
                _ => None,
            };
            let sent = if !self.command_worker_open() {
                Err(TrySendError::Disconnected(work))
            } else {
                worker.commands.try_send(work)
            };
            match sent {
                Ok(()) => {
                    self.command_epoch = epoch;
                    self.command_lane = if pending_command {
                        CommandLane::Owner
                    } else {
                        CommandLane::Background
                    };
                    if recovery.is_some() {
                        self.held_recovery.in_flight = recovery;
                    }
                    self.dirty |= action;
                    if older.is_some() {
                        self.transcript.older_fetch = older;
                        self.dirty = true;
                    }
                    if snapshot {
                        self.link.snapshot_inflight = true;
                    }
                }
                Err(error) => {
                    // A browsing request can fail while a Send receipt is
                    // outstanding. Only a failed queued mutation owns the slot.
                    if pending_command {
                        self.clear_mutation_progress();
                    }
                    let (work, reason) = match error {
                        TrySendError::Full(work) => (work, "Host worker mailbox full"),
                        TrySendError::Disconnected(work) => (work, "Host worker unavailable"),
                    };
                    let not_attempted = || Err(OperationError::NotAttempted(reason.into()));
                    match &work {
                        Work::Models { .. } => self.popup.pending_picker = None,
                        Work::Interrupt { .. } => self.interrupt_during_attach = false,
                        _ => {}
                    }
                    if matches!(work, Work::BoardRead { .. }) {
                        self.board.retry_due();
                    }
                    match work {
                        Work::Commands(id) => {
                            if self
                                .popup
                                .deferred_slash
                                .take_if(|draft| draft.id == id)
                                .is_some()
                            {
                                self.slash_submission_not_attempted(reason);
                            }
                            self.command_errors.insert(id, reason.into());
                            self.dirty = true;
                        }
                        Work::DirectorFresh { params, revision } => {
                            self.fresh_done(
                                params,
                                revision,
                                Err(OperationError::NotAttempted(reason.into())),
                            );
                        }
                        Work::ProjectAuthority(request) => {
                            self.direct_read_completed(request, Err(reason.into()));
                        }
                        Work::RecoverHeld(params) => self.recover_held_done(
                            params,
                            Err(OperationError::NotAttempted(reason.into())),
                        ),
                        Work::Respond { agent, id, .. } => {
                            self.answer_failed(
                                agent,
                                id,
                                OperationError::NotAttempted(reason.into()),
                            );
                        }
                        Work::Action(_) => self.action_setup_failed(reason.into()),
                        Work::Hydrate {
                            before: Some(_), ..
                        } => {
                            self.cancel_older_step();
                            self.notice(
                                Severity::Error,
                                "Older history not loaded: host worker unavailable",
                            );
                        }
                        Work::ChatState(request) => {
                            self.chat_state_loaded(request, Err("Host worker unavailable".into()))
                        }
                        Work::SetChatBlockSeen(params) => {
                            self.chat_seen_done(params, not_attempted())
                        }
                        Work::SetChatPresentation(params) => {
                            self.chat_presentation_done(params, not_attempted())
                        }
                        Work::OpenPanel { generation, .. } | Work::Panel { generation, .. } => {
                            self.panel_not_dispatched(generation);
                        }
                        Work::Remove { id, choice } => self.removed(
                            &id,
                            choice,
                            Err(OperationError::NotAttempted(reason.into())),
                        ),
                        Work::DeskRead(request) => self.desk_read_done(request, Err(reason.into())),
                        Work::DeskWrite(request) => self.desk_write_done(
                            request,
                            Err(OperationError::NotAttempted(reason.into())),
                        ),
                        Work::ArtifactUnpublish(plan) => self.artifact_unpublished(
                            *plan,
                            Err(OperationError::NotAttempted(reason.into())),
                        ),
                        Work::ArtifactsList(generation) => {
                            self.artifacts
                                .complete(generation, Err("Host worker unavailable".into()));
                            self.notice(
                                Severity::Error,
                                "Host worker unavailable; operation not started",
                            );
                        }
                        _ => self.notice(
                            Severity::Error,
                            "Host worker unavailable; operation not started",
                        ),
                    }
                }
            }
        }
        None
    }

    fn command_worker_closed(&mut self) {
        self.command_epoch = None;
        self.project_status_worker_closed();
        self.held_recovery_worker_closed();
        let lane = std::mem::replace(&mut self.command_lane, CommandLane::Closed);
        self.queued_operations.clear();
        // Mutating Host calls are guarded in the worker and send their typed
        // receipt before retiring it. The owner-slot Models read can lose its
        // reply here, but cannot have applied a configuration change.
        if lane == CommandLane::Owner {
            self.clear_mutation_progress();
            self.interrupt_during_attach = false;
            self.popup.pending_picker = None;
        }
        // These waits are owned by the command worker, not the editor or
        // the detached receipt lanes. Losing a read cannot submit the draft.
        self.commands_due = false;
        self.direct_disconnected();
        let deferred_slash = self.popup.deferred_slash.take().is_some();
        self.panel_worker_closed();
        self.cancel_older_step();
        self.transcript.older_due = false;
        self.transcript.older_fetch = None;
        self.link.snapshot_inflight = false;
        if lane != CommandLane::Idle {
            self.notice(
                Severity::Error,
                "Host worker stopped without a command reply",
            );
        }
        self.chat_command_worker_closed();
        if deferred_slash {
            self.slash_submission_not_attempted("host worker stopped");
        }
        // Setup only constructs a job. Neither a queued setup nor a lost
        // setup reply started an action; a running action has its own lane.
        if let Some(action) = &self.action
            && action.events.is_none()
        {
            let reason = if action.request.is_some() {
                "Host worker unavailable"
            } else {
                "Host worker stopped during action setup"
            };
            self.action_setup_failed(reason.into());
        }
    }

    pub(super) fn attachment_send_pending(&self, id: &AgentId) -> bool {
        self.pending.as_ref().is_some_and(|work| {
            matches!(work, Work::Send(submission)
            if &submission.id == id && submission.attachments.is_some())
        }) || self.send_wait.as_ref().is_some_and(|wait| {
            &wait.id == id
                && wait
                    .chat
                    .as_ref()
                    .is_some_and(|send| send.attachments.is_some())
        })
    }

    pub(super) fn current_draft_send_pending(&self) -> bool {
        if self.current_topic_send_unconfirmed().is_some() || self.chat_draft_is_unconfirmed() {
            return true;
        }
        let Some(agent) = &self.editor_agent else {
            return false;
        };
        let topic = self.bound_topic();
        let revision = self.editor_revision;
        if topic.is_none() && self.attachment_send_pending(agent) {
            return true;
        }
        self.pending.as_ref().is_some_and(|work| matches!(work, Work::Send(submission)
            if &submission.id == agent && submission.revision == revision && submission.topic.as_ref().map(|(_, id, _)| id) == topic))
            || self.send_wait.as_ref().is_some_and(|wait| &wait.id == agent
                && wait.clear_revision == Some(revision)
                && wait.topic.as_ref().map(|(_, id, _)| id) == topic)
    }

    pub(super) fn register_send(&mut self, submission: &super::Submission) -> ReceiptId {
        let key = self.receipt_key();
        self.send_wait = Some(SendWait {
            key,
            id: submission.id.clone(),
            epoch: self.epoch(&submission.id),
            clear_revision: Some(submission.revision),
            chat: submission.topic.is_none().then(|| submission.clone()),
            topic: submission.topic.clone(),
        });
        key
    }

    /// Split receipt waits at dispatch, not after taking the command mailbox.
    fn dispatch_receipt(
        &mut self,
        worker: &Worker,
        work: Work,
        epoch: Option<&Epoch>,
    ) -> Option<Work> {
        let failed = match work {
            Work::RecoverHeld(ref params) if !self.recover_held_dispatchable(params) => {
                self.recover_held_done(
                    params.clone(),
                    Err(OperationError::NotAttempted(
                        "Held input or project authority changed".into(),
                    )),
                );
                return None;
            }
            Work::Dequeue(ref id) if !self.native_dequeue_dispatchable(id) => {
                self.clear_mutation_progress();
                self.notice(
                    Severity::Warning,
                    "Live queue context changed · nothing taken back",
                );
                return None;
            }
            Work::ReplyHandoff(params) => {
                let key = self.begin_handoff(&params.target, true)?;
                worker.spawn_receipt(
                    move |transport| transport.reply_handoff(params).map(Some),
                    move |result| Receipt::Handoff { key, result },
                )
            }
            Work::DismissHandoff(target) => {
                let key = self.begin_handoff(&target, false)?;
                worker.spawn_receipt(
                    move |transport| transport.dismiss_handoff(target).map(|()| None),
                    move |result| Receipt::Handoff { key, result },
                )
            }
            Work::ProjectCreate(params) => {
                self.clear_mutation_progress();
                let key = demi_protocol::project::ProjectCreateStatusParams {
                    director_id: params.director_id.clone(),
                    operation_id: params.operation_id.clone(),
                };
                if !self.drain_feed() || !self.project_create_dispatchable(&params) {
                    self.project_create_done(
                        key,
                        Err(OperationError::NotAttempted(
                            "Director context changed · draft kept".into(),
                        )),
                    );
                    return None;
                }
                worker.spawn_receipt(
                    move |transport| transport.project_create(params),
                    move |result| Receipt::ProjectCreated { key, result },
                )
            }
            Work::Send(submission) => {
                if submission.topic.is_none() {
                    // Apply already-arrived Rows before starting the separate
                    // transport, then re-check both the held and handler fences.
                    let caught_up = self.drain_feed();
                    if epoch.is_some_and(|bound| !self.epoch_current(bound)) {
                        self.chat_send_not_attempted(
                            &submission,
                            "Conversation changed; review the draft before sending",
                        );
                        return None;
                    }
                    if let Some(reason) = self.attachment_send_block(&submission) {
                        self.chat_send_not_attempted(&submission, reason);
                        return None;
                    }
                    if let Some(reason) = self.chat_send_dispatch_block(&submission, caught_up) {
                        self.chat_send_not_attempted(&submission, reason);
                        return None;
                    }
                    if !self.direct_valid_send_fence(&submission) {
                        self.chat_send_not_attempted(
                            &submission,
                            "Project authority changed; draft kept",
                        );
                        return None;
                    }
                }
                let id = submission.id.clone();
                let shared_reply = submission.topic.is_none() && self.direct_shared_reply(&id);
                let conversation_generation = epoch
                    .filter(|bound| self.fresh.available && self.tracked_conversation(bound))
                    .map(|bound| bound.generation);
                let key = self.register_send(&submission);
                worker.spawn_receipt(
                    move |transport| {
                        if let Some(bundle) = submission.attachments {
                            transport.send_with_attachments(bundle.params)
                        } else if let Some((route, topic_id, operation_id)) = submission.topic {
                            match route {
                                super::TopicSendRoute::Legacy(scope) => {
                                    transport.topic_send(demi_protocol::topics::TopicSendParams {
                                        conversation_generation,
                                        scope,
                                        topic_id,
                                        operation_id,
                                        text: submission.text,
                                    })
                                }
                                super::TopicSendRoute::Director { scope, create } => transport
                                    .director_topic_send(
                                        demi_protocol::topics::DirectorTopicSendParams {
                                            conversation_generation,
                                            director_id: scope.director_id,
                                            topic_id,
                                            operation_id,
                                            text: submission.text,
                                            create,
                                        },
                                    ),
                            }
                        } else {
                            transport.send_with_fences(
                                submission.id,
                                submission.text,
                                submission.mode,
                                submission.authority,
                                conversation_generation,
                                shared_reply,
                            )
                        }
                    },
                    move |result| Receipt::Sent { key, id, result },
                )
            }
            Work::ProjectTransfer {
                lead,
                operation_id,
                command,
            } => {
                self.clear_mutation_progress();
                if !self.direct_transfer_dispatchable(&lead, &operation_id) {
                    self.direct_transfer_completed(
                        lead,
                        operation_id,
                        Err(OperationError::NotAttempted(
                            "Project authority changed before submission".into(),
                        )),
                    );
                    return None;
                }
                worker.spawn_receipt(
                    move |transport| match command {
                        super::TransferCommand::TakeQuiet(params) => {
                            transport.project_take_quiet(params)
                        }
                        super::TransferCommand::TakeArchive(params) => {
                            transport.project_take_archive(params)
                        }
                        super::TransferCommand::HandbackQuiet(params) => {
                            transport.project_handback_quiet(params)
                        }
                        super::TransferCommand::HandbackLive(params) => {
                            transport.project_handback_live(params)
                        }
                    },
                    move |result| Receipt::ProjectTransfer {
                        lead,
                        operation_id,
                        result,
                    },
                )
            }
            Work::Respond {
                ref agent,
                ref id,
                ref authority,
                ..
            } if self.direct_answer_fence(agent, id).as_ref() != Some(authority) => {
                self.clear_mutation_progress();
                self.answer_failed(
                    agent.clone(),
                    id.clone(),
                    OperationError::NotAttempted(
                        "Project authority changed before answering".into(),
                    ),
                );
                return None;
            }
            Work::Compact {
                id, instructions, ..
            } => {
                self.clear_mutation_progress();
                let key = self.receipt_key();
                self.compacting.insert(
                    id.clone(),
                    CompactionWait {
                        owner: CompactionOwner::Slash(key),
                        observed_start: false,
                    },
                );
                let target = id.clone();
                let generation = epoch.map(|bound| bound.generation);
                worker.spawn_receipt(
                    move |transport| transport.compact(target, instructions, generation),
                    move |result| Receipt::Compacted {
                        key,
                        id,
                        generation,
                        result,
                    },
                )
            }
            Work::Tree(job) => {
                self.dispatch_tree(worker, job);
                return None;
            }
            work => return Some(work),
        };
        if let Some(receipt) = failed {
            self.complete_receipt(receipt);
        }
        None
    }

    pub(super) fn subscribed(&mut self, result: Result<Box<dyn Subscription>, String>) {
        match result.and_then(|mut sub| {
            let reporter = sub.input_reporter();
            Ok((spawn_feed(sub)?, reporter))
        }) {
            Ok((feed, reporter)) => {
                self.link.feed = Some(feed);
                self.link.input_reporter = reporter;
                self.link.reported_input_monotonic_ms = None;
                self.link.state = Link::Up;
                self.link.lists_due = true;
                self.link.connected = true;
                self.link.problem = None;
                self.refresh_visible_desk_updates();
                if self.focus == Focus::Board {
                    self.board.refresh();
                }
                self.dirty = true;
                // Resume the wire from the last cursor, and refresh the page
                // once per connection. Events arriving meanwhile are buffered
                // and deduplicated against that page's boundary.
                self.rehydrate();
            }
            Err(error) => {
                self.link.state = Link::Down(Instant::now() + RECONNECT);
                self.lost(disconnected_status(error));
            }
        }
    }

    fn action_event(&mut self) -> Option<Foreground> {
        let pending = self.action.as_mut()?;
        let event = match pending.events.as_ref()?.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => ActionEvent::Done(Err(OperationError::Unconfirmed(
                "host action ended without a result".into(),
            ))),
        };
        match event {
            ActionEvent::Ready(action, done) => {
                pending.ready = true;
                self.dirty = true;
                Some(Foreground { action, done })
            }
            ActionEvent::Done(result) => {
                let id = pending.agent.clone();
                let attach = pending.attach;
                self.action = None;
                let name = self.agent_name(&id);
                match result {
                    Ok(ActionOutput::Attach {
                        state: LeaseState::Completed,
                        detail,
                        command_failed,
                    }) => {
                        if command_failed {
                            self.operation_issue(
                                RecoveryOrigin::Attach(id),
                                Severity::Error,
                                format!("Attach command for {name} failed; handback confirmed"),
                                detail,
                            );
                        } else {
                            self.notice(
                                Severity::Info,
                                format!("Writer returned to Demi · {name}. No draft sent."),
                            );
                        }
                    }
                    Ok(ActionOutput::Attach {
                        state: LeaseState::Attached,
                        command_failed: false,
                        ..
                    }) => {
                        self.notice(Severity::Info, format!("Rejoin with Space a a. Pi still owns {name}'s writer; quit Pi there to give it back."));
                    }
                    Ok(ActionOutput::Attach {
                        state,
                        detail,
                        command_failed,
                    }) => {
                        let (outcome, severity) = match state {
                            LeaseState::Releasing => ("still releasing", Severity::Warning),
                            LeaseState::Attached => ("lease retained", Severity::Warning),
                            LeaseState::Resuming => ("resuming; not yet ready", Severity::Warning),
                            LeaseState::Failed => ("lease failed", Severity::Error),
                            LeaseState::Completed => unreachable!("completed attach handled above"),
                        };
                        let severity = if command_failed {
                            Severity::Error
                        } else {
                            severity
                        };
                        self.attach_recovery(id, severity, outcome, detail);
                    }
                    Ok(ActionOutput::Status(status)) if attach => {
                        self.attach_recovery(
                            id,
                            Severity::Warning,
                            "handback not confirmed",
                            status,
                        );
                    }
                    Ok(ActionOutput::Status(status)) => self.notice(Severity::Info, status),
                    Ok(ActionOutput::Warning(status)) => self.notice(Severity::Warning, status),
                    Ok(ActionOutput::Review(status, notes)) => {
                        self.offer_review_notes(status, notes)
                    }
                    Err(OperationError::Unconfirmed(error)) if attach => {
                        self.attach_recovery(id, Severity::Error, "handback not confirmed", error);
                    }
                    Err(OperationError::NotAttempted(error)) if attach => self.operation_issue(
                        RecoveryOrigin::Attach(id),
                        Severity::Error,
                        format!("Attach to {name} not attempted"),
                        error,
                    ),
                    Err(OperationError::Refused(error)) if attach => self.operation_issue(
                        RecoveryOrigin::Attach(id),
                        Severity::Error,
                        format!("Attach to {name} failed"),
                        error,
                    ),
                    Err(
                        OperationError::NotAttempted(error)
                        | OperationError::Refused(error)
                        | OperationError::Unconfirmed(error),
                    ) => {
                        self.notice(
                            Severity::Error,
                            format!("Review for {name} failed: {error}"),
                        );
                    }
                }
                self.dirty = true;
                None
            }
        }
    }

    fn attach_recovery(&mut self, id: AgentId, severity: Severity, outcome: &str, detail: String) {
        let name = self.agent_name(&id);
        self.recovery(
            RecoveryOrigin::Attach(id),
            severity,
            format!("Attach to {name}: {outcome}"),
            format!("Attach to {name}: {outcome}. {detail} Inspect this agent’s lease before resuming or forcing release. Demi did not retry."),
        );
    }

    pub(super) fn mutation_error(
        &mut self,
        verb: &'static str,
        id: AgentId,
        error: OperationError,
        check: &str,
    ) {
        let name = self.agent_name(&id);
        let mut title = verb.to_owned();
        title[..1].make_ascii_uppercase();
        match error {
            OperationError::NotAttempted(error) => {
                self.notice(
                    Severity::Error,
                    format!("{title} {name} not attempted: {error}"),
                );
            }
            OperationError::Refused(error) => {
                self.notice(Severity::Error, format!("{title} {name} refused: {error}"));
            }
            OperationError::Unconfirmed(error) => self.recovery(
                RecoveryOrigin::Mutation(verb, id),
                Severity::Error,
                format!("{title} {name} not confirmed"),
                format!("{title} {name} was not confirmed: {error}. {check} Demi did not retry."),
            ),
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn complete(&mut self, reply: Completion) {
        // This channel has one producer and at most one admitted command.
        let previous_lane = std::mem::replace(&mut self.command_lane, CommandLane::Idle);
        self.dirty = true;
        if let Some(epoch) = self.command_epoch.take()
            // Resume can itself advance the conversation epoch. Its receipt
            // names the original target; opening a review has its own check.
            && !matches!(reply, Completion::Resumed(..))
        {
            self.drain_feed();
            if !self.epoch_current(&epoch) {
                // A typed refusal proves no effect. Report it without
                // applying any part of a previous conversation's completion.
                let refusal = match &reply {
                    Completion::Interrupted {
                        id,
                        result: Err(OperationError::Refused(reason)),
                    } => Some(("Interrupt", id, reason)),
                    Completion::Controlled {
                        id,
                        action: AgentControl::SetSessionName { .. },
                        result: Err(OperationError::Refused(reason)),
                    } => Some(("Name", id, reason)),
                    Completion::Configured {
                        id,
                        result: Err(OperationError::Refused(reason)),
                    } => Some(("Configure", id, reason)),
                    Completion::Controlled {
                        id,
                        action: AgentControl::ExportHtml { .. },
                        result: Err(OperationError::Refused(reason)),
                    } => Some(("Export", id, reason)),
                    _ => None,
                };
                if let Some((verb, id, reason)) = refusal
                    && id == &epoch.id
                    && self.conversation_generation(id) > epoch.generation
                {
                    let name = self.agent_name(id);
                    self.notice(Severity::Error, format!("{verb} {name} refused: {reason}"));
                }
                if previous_lane == CommandLane::Owner {
                    self.clear_mutation_progress();
                }
                match reply {
                    Completion::Dequeued {
                        id,
                        result: Ok(receipt),
                    } => {
                        self.previous_queue_receipt(&id, "dequeue", receipt);
                    }
                    Completion::Interrupted { id, result } => {
                        self.interrupt_during_attach = false;
                        if let Ok(receipt) = result {
                            self.previous_queue_receipt(&id, "interrupt", receipt);
                        }
                    }
                    _ => {}
                }
                return;
            }
        }
        self.sync_editor_agent();
        match reply {
            Completion::Subscribed(result) => self.subscribed(result),
            Completion::Snapshot(result) => self.apply_snapshot(result),
            Completion::ProjectAuthority(request, result) => {
                self.direct_read_completed(request, result.map(|state| *state))
            }
            Completion::DirectorFresh {
                params,
                revision,
                result,
            } => self.fresh_done(params, revision, result),
            Completion::DirectorRepos(generation, result) => {
                if let Some(dialog) = self.director_create.as_mut()
                    && dialog.repo_request == Some(generation)
                {
                    dialog.repo_cursor = 0;
                    dialog.repos = Some(result);
                    self.dirty = true;
                }
            }
            Completion::DirectorCreated {
                requested_name,
                requested_repo_keys,
                result,
            } => {
                self.clear_mutation_progress();
                match result {
                    Ok(created) => {
                        self.pending_root_focus = Some(created.id.clone());
                        self.select_director_thread(&created.id);
                        self.sync_editor_agent();
                        self.notice(Severity::Info, format!("Created director {}", created.name));
                    }
                    Err(OperationError::NotAttempted(error) | OperationError::Refused(error)) => {
                        self.director_create = Some(DirectorCreateDialog {
                            name: requested_name,
                            checked: requested_repo_keys.into_iter().collect(),
                            issue: Some((Severity::Error, error)),
                            ..DirectorCreateDialog::default()
                        });
                    }
                    Err(OperationError::Unconfirmed(error)) => self.recovery(
                        RecoveryOrigin::DirectorCreate(requested_name.clone()),
                        Severity::Error,
                        format!("Create director {requested_name} not confirmed"),
                        format!("Creation was not confirmed: {error}. Inspect your director threads before creating {requested_name} again. Demi did not retry."),
                    ),
                }
            }
            Completion::ArtifactUnpublished(plan, result) => {
                self.artifact_unpublished(*plan, result)
            }
            Completion::ArtifactsListed(generation, result) => {
                if self.check_artifacts_target() {
                    self.artifacts.complete(generation, result);
                    self.dirty = true;
                }
            }
            Completion::BoardRead {
                generation,
                request,
                result,
            } => {
                self.board.complete(generation, request, result);
                self.dirty = true;
            }
            Completion::DeskRead(request, result) => self.desk_read_done(request, result),
            Completion::DeskWrite(request, result) => self.desk_write_done(request, result),
            Completion::ChatState { request, result } => self.chat_state_loaded(request, result),
            Completion::SetChatBlockSeen { params, result } => self.chat_seen_done(params, result),
            Completion::SetChatPresentation { params, result } => {
                self.chat_presentation_done(params, result)
            }
            Completion::Hydrated {
                id,
                visit,
                before,
                result,
            } if visit == self.chat.visit
                && self.transcript.agent.as_ref() == Some(&id)
                && self.selected.as_ref() == Some(&id) =>
            {
                if self.transcript.older_fetch == before {
                    self.transcript.older_fetch = None;
                }
                match result {
                    Ok(page) => self.hydrated(before, page),
                    Err(error) if self.page_current(before) => {
                        self.lost(disconnected_status(format_args!("transcript: {error}")))
                    }
                    Err(_) => {}
                }
            }
            Completion::Hydrated { .. } => {}
            Completion::Responded {
                agent,
                id,
                revision,
                result,
            } => {
                self.clear_mutation_progress();
                match result {
                    Ok(()) => self.answer_succeeded(agent, id, revision),
                    Err(error) => self.answer_failed(agent, id, error),
                }
            }
            Completion::RecoveredHeld { params, result } => self.recover_held_done(params, result),
            Completion::Dequeued { id, result } => {
                self.clear_mutation_progress();
                let name = self.agent_name(&id);
                match result.map(|receipt| self.queue_receipt(&id, "dequeue", receipt)) {
                    Ok(None) => {}
                    Ok(Some(0)) => {
                        self.report(Ok(format!("Nothing of yours is queued for {name}")))
                    }
                    Ok(Some(n)) => self.report(Ok(format!(
                        "{n} queued message(s) returned to {name}'s draft"
                    ))),
                    Err(error) => self.mutation_error(
                        "dequeue",
                        id,
                        error,
                        "Inspect the queue and originating draft before trying again.",
                    ),
                }
            }
            Completion::Interrupted { id, result } => self.on_interrupted(id, result),
            Completion::Stopped {
                id,
                mode,
                before,
                result,
            } => {
                self.clear_mutation_progress();
                let name = self.agent_name(&id);
                let (verb, label) = match mode {
                    StopMode::Park => ("park", "Park"),
                    StopMode::Kill => ("kill", "Kill"),
                };
                match result {
                    Err(error) => self.mutation_error(
                        verb,
                        id,
                        error,
                        "Check the agent’s current lifecycle before trying again.",
                    ),
                    Ok(now) => {
                        let changed = before.as_ref() != Some(&now);
                        match (mode, &now) {
                            (StopMode::Park, Lifecycle::Parked { .. }) if changed => {
                                self.notice(Severity::Info, format!("Parked {name}"));
                            }
                            (StopMode::Kill, Lifecycle::Stopped(_)) if changed => {
                                self.notice(Severity::Info, format!("Killed {name}"));
                            }
                            _ => self.notice(
                                Severity::Warning,
                                format!(
                                    "{label} {name} changed nothing: it is {}",
                                    lifecycle_name(&now)
                                ),
                            ),
                        }
                    }
                }
            }
            Completion::Removed { id, choice, result } => self.removed(&id, choice, result),
            Completion::Resumed(plan, result) => self.on_resumed(plan, result),
            Completion::Panel {
                generation,
                disconnect,
                result,
            } => self.panel_reply(generation, disconnect, result),
            Completion::Commands { id, result } => {
                let deferred = self
                    .popup
                    .deferred_slash
                    .take_if(|deferred| deferred.id == id);
                match result {
                    Ok(commands) => {
                        self.command_errors.remove(&id);
                        self.commands.insert(id.clone(), commands);
                        if let Some(submission) = deferred
                            && self.command_draft_current(&submission)
                        {
                            self.submit_input(submission);
                        }
                    }
                    Err(error) => {
                        if self.selected.as_ref() == Some(&id)
                            && !self.has_unloaded_catalog_popup(&id)
                        {
                            self.notice(
                                Severity::Error,
                                format!("Slash commands unavailable: {error}"),
                            );
                        }
                        if self.agents.iter().any(|agent| agent.id == id) {
                            self.command_errors.insert(id, error);
                        }
                    }
                }
                self.dirty = true;
            }
            Completion::Configured { id, result } => {
                self.clear_mutation_progress();
                let name = self.agent_name(&id);
                match result {
                    Ok(r) => {
                        let model = r
                            .model
                            .map_or_else(|| "model unchanged".into(), |m| format!("model {m}"));
                        let thinking = r
                            .thinking
                            .map_or_else(String::new, |t| format!(" · thinking {t}"));
                        self.notice(
                            Severity::Info,
                            format!("Configured {name}: {model}{thinking}"),
                        );
                    }
                    Err(OperationError::Refused(error)) => self.operation_issue(
                        RecoveryOrigin::Mutation("configure", id),
                        Severity::Error,
                        format!("Configure {name} refused"),
                        error,
                    ),
                    Err(error) => self.mutation_error(
                        "configure",
                        id,
                        error,
                        "Check the current model and thinking level before configuring again.",
                    ),
                }
            }
            Completion::Models {
                id,
                kind,
                revision,
                cycle,
                result,
            } => self.on_models(id, kind, revision, cycle, result),
            Completion::Controlled { id, action, result } => self.on_controlled(id, action, result),
            Completion::Action(result) => match result.and_then(spawn_action) {
                Ok(events) => {
                    if let Some(pending) = &mut self.action {
                        pending.events = Some(events);
                    }
                }
                Err(error) => self.action_setup_failed(error),
            },
        }
    }

    pub(super) fn action_setup_failed(&mut self, error: String) {
        let Some(action) = self.action.take() else {
            return;
        };
        let name = self.agent_name(&action.agent);
        if action.attach {
            self.operation_issue(
                RecoveryOrigin::Attach(action.agent),
                Severity::Error,
                format!("Attach to {name} not attempted"),
                error,
            );
        } else {
            self.notice(
                Severity::Error,
                format!("Review for {name} not started: {error}"),
            );
        }
    }

    pub(super) fn complete_receipt(&mut self, receipt: Receipt) {
        self.sync_editor_agent();
        match receipt {
            Receipt::Handoff { key, result } => self.handoff_done(key, result),
            Receipt::ProjectCreated { key, result } => self.project_create_done(key, result),
            Receipt::Sent { key, id, result } => {
                let Some(wait) = self
                    .send_wait
                    .as_ref()
                    .filter(|wait| wait.key == key && wait.id == id)
                else {
                    return;
                };
                let attachment = wait
                    .chat
                    .as_ref()
                    .and_then(|chat| chat.attachments.as_ref());
                // This RPC only admits a direct send to an idle, running
                // agent. Never infer take-back identity from an unexpected
                // disposition or let an unexpected queue admission resend.
                let result = match result {
                    Ok(Disposition::Queued | Disposition::Relaunched) if attachment.is_some() => {
                        Err(OperationError::Unconfirmed(
                            "Unexpected attachment send disposition".into(),
                        ))
                    }
                    other => other,
                };
                // A positive receipt may affect the draft, so wait for the
                // replacement row after reconnect. A lost receipt needs no
                // current row to preserve the original draft's Check.
                let unconfirmed = matches!(result, Err(OperationError::Unconfirmed(_)));
                let caught_up = !self.tracked_conversation(&wait.epoch)
                    || (self.drain_feed() && self.telemetry_current());
                if !caught_up && !unconfirmed {
                    self.deferred_send_receipt = Some(Receipt::Sent { key, id, result });
                    return;
                }
                let wait = self.send_wait.take().unwrap();
                self.clear_mutation_progress();
                let current = self.epoch_current(&wait.epoch);
                if !current && !unconfirmed {
                    // Preserve the new conversation's text. Confirmed files,
                    // however, are no longer unsent refs available for reuse.
                    if result.is_err() {
                        self.send_failure_notice(
                            &id,
                            Severity::Info,
                            "Not sent · conversation changed; review the draft before sending",
                        );
                    } else if let Some(bundle) = wait
                        .chat
                        .as_ref()
                        .and_then(|chat| chat.attachments.as_ref())
                    {
                        self.clear_accepted_attachment_draft(&bundle.params, None);
                        self.notice(
                            Severity::Info,
                            "Files sent before reset · check draft before sending again",
                        );
                    } else {
                        self.notice(Severity::Info, "Accepted before reset · draft kept");
                    }
                    return;
                }
                if let Some(topic) = wait.topic {
                    let refresh = current && caught_up && self.telemetry_current();
                    self.complete_topic_send(topic, wait.clear_revision, result, refresh);
                    self.dirty = true;
                    return;
                }
                let name = self.agent_name(&id);
                match result {
                    Ok(disposition) => {
                        if let Some(bundle) = wait
                            .chat
                            .as_ref()
                            .and_then(|chat| chat.attachments.as_ref())
                        {
                            self.clear_send_failure_notice(&id);
                            self.clear_accepted_attachment_draft(
                                &bundle.params,
                                wait.clear_revision,
                            );
                        } else if let Some(revision) = wait.clear_revision {
                            self.clear_sent_draft(&id, revision);
                        }
                        if disposition == Disposition::Queued {
                            self.notice(Severity::Info, format!("Message queued for {name}"));
                        }
                    }
                    Err(OperationError::NotAttempted(error)) => {
                        self.send_failure_notice(
                            &id,
                            Severity::Error,
                            format!("Send to {name} not attempted: {error}"),
                        );
                    }
                    Err(OperationError::Refused(error)) => {
                        self.send_failure_notice(
                            &id,
                            Severity::Error,
                            format!("Send to {name} refused: {error}"),
                        );
                    }
                    Err(OperationError::Unconfirmed(error)) => {
                        if let Some(submission) = wait.chat {
                            self.chat_send_unconfirmed(
                                submission,
                                wait.epoch.generation,
                                name,
                                error,
                            );
                        }
                    }
                }
            }
            Receipt::Compacted {
                key,
                id,
                generation,
                result,
            } => {
                if !self.release_compaction(&id, CompactionOwner::Slash(key)) {
                    // A reset clears the previous writer's progress slot. A
                    // typed refusal can still explain why the action didn't run.
                    if generation.is_some_and(|old| old < self.conversation_generation(&id))
                        && let Err(error @ OperationError::Refused(_)) = result
                    {
                        self.mutation_error("compact", id, error, "");
                    }
                    return;
                }
                self.dirty = true;
                let name = self.agent_name(&id);
                match result {
                    Ok(r) => {
                        let before = r
                            .tokens_before
                            .map_or_else(|| "?".into(), |n| n.to_string());
                        let after = r
                            .estimated_tokens_after
                            .map_or_else(|| "?".into(), |n| n.to_string());
                        self.notice(
                            Severity::Info,
                            format!("Compacted {name} ({before} tokens before; ~{after} after)"),
                        );
                    }
                    Err(error) => self.mutation_error(
                        "compact",
                        id,
                        error,
                        "Inspect the transcript and session stats before compacting again.",
                    ),
                }
            }
            Receipt::TreeTarget { batch, id, result } => self.tree_target_done(batch, id, result),
            Receipt::ProjectTransfer {
                lead,
                operation_id,
                result,
            } => self.direct_transfer_completed(lead, operation_id, result),
        }
    }

    fn on_resumed(
        &mut self,
        mut plan: Box<super::ResumePlan>,
        result: OperationResult<ResumeResult>,
    ) {
        self.clear_mutation_progress();
        match result {
            Ok(ResumeResult {
                writer_review: Some(review),
                recovered_after_reboot: false,
            }) if plan.writer_review.is_none()
                && self.drain_feed()
                && matches!(
                    self.input_owner(),
                    super::InputOwner::Desk | super::InputOwner::Pane
                )
                && plan.is_current(self) =>
            {
                plan.writer_review = Some(review);
                self.open_operation_review(super::ConfirmationKind::Writer(plan));
            }
            Ok(ResumeResult {
                writer_review: Some(_),
                ..
            }) => self.notice(
                Severity::Warning,
                format!(
                    "Writer review for {} not opened. Use Resume again to review.",
                    plan.name()
                ),
            ),
            Ok(receipt) => {
                let name = plan.name();
                let text = if plan.writer_review.is_some() {
                    format!("Resume requested for {name} · old writer confirmed stopped")
                } else if receipt.recovered_after_reboot {
                    format!("Resume requested for {name} after reboot")
                } else {
                    format!("Resumed {name}")
                };
                self.notice(Severity::Info, text);
            }
            Err(error) => self.mutation_error(
                "resume",
                plan.id().clone(),
                error,
                "Check the agent’s current lifecycle before retrying.",
            ),
        }
    }

    fn on_interrupted(&mut self, id: AgentId, result: OperationResult<InterruptResult>) {
        self.clear_mutation_progress();
        let during_attach = std::mem::take(&mut self.interrupt_during_attach);
        let name = self.agent_name(&id);
        match result.map(|receipt| self.queue_receipt(&id, "interrupt", receipt)) {
            Err(error) => self.mutation_error(
                "interrupt",
                id,
                error,
                "Inspect the turn and queue before interrupting again.",
            ),
            Ok(None) => {}
            // A late receipt must not replace the attach return guidance.
            Ok(Some(0)) if during_attach && self.action.is_none() => {}
            Ok(Some(0)) => self.notice(Severity::Info, format!("Interrupt requested for {name}")),
            Ok(Some(n)) => self.notice(
                Severity::Info,
                format!("Interrupt requested for {name}; {n} queued message(s) returned to {name}’s draft"),
            ),
        }
    }

    fn on_controlled(
        &mut self,
        id: AgentId,
        action: AgentControl,
        result: OperationResult<AgentControlResult>,
    ) {
        self.clear_mutation_progress();
        let name = self.agent_name(&id);
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                match (&action, error) {
                    (AgentControl::SetSessionName { .. }, error) => self.mutation_error(
                        "name",
                        id,
                        error,
                        "Check the current session name before trying again.",
                    ),
                    (AgentControl::ExportHtml { .. }, error) => self.mutation_error(
                        "export",
                        id,
                        error,
                        "Check the requested output before trying again.",
                    ),
                    (
                        _,
                        OperationError::NotAttempted(error)
                        | OperationError::Refused(error)
                        | OperationError::Unconfirmed(error),
                    ) => {
                        self.notice(
                            Severity::Error,
                            format!("Session command for {name} failed: {error}"),
                        );
                    }
                }
                return;
            }
        };
        let result = match value {
            AgentControlResult::SessionStats(stats) => {
                Ok(format!("{name}: {}", session_summary(&stats)))
            }
            AgentControlResult::SessionName { name: current } => match action {
                AgentControl::SetSessionName { name: session_name } => {
                    Ok(format!("Updated {name}'s session name to {session_name}"))
                }
                _ => Ok(current.map_or_else(
                    || format!("{name}: session has no display name"),
                    |current| format!("{name}: session {current}"),
                )),
            },
            AgentControlResult::Exported { path } => Ok(format!("{name}: exported to {path}")),
            AgentControlResult::AssistantText { .. }
                if !matches!(action, AgentControl::CopyAssistantText)
                    || !std::mem::take(&mut self.copies.assistant_requested) =>
            {
                Ok("Copy canceled".into())
            }
            AgentControlResult::AssistantText { text: Some(text) } => {
                self.copy_report(text, format!("Copied {name}'s last assistant response"));
                return;
            }
            AgentControlResult::AssistantText { text: None } => {
                Ok(format!("{name}: no assistant response to copy"))
            }
        };
        self.report(result);
    }

    fn on_models(
        &mut self,
        id: AgentId,
        kind: PickerKind,
        revision: Option<u64>,
        cycle: bool,
        result: Result<ModelsResult, String>,
    ) {
        self.clear_mutation_progress();
        if cycle {
            let caught_up = self.drain_feed();
            if self
                .popup
                .pending_thinking_cycle
                .take()
                .is_some_and(|(agent, scope)| {
                    caught_up
                        && agent == id
                        && self.input_owner() == InputOwner::Pane
                        && self.leader_anchor() == scope
                })
            {
                self.apply_next_thinking(id, result);
            }
            return;
        }
        let Some(pending) = self.popup.pending_picker.take_if(|pending| {
            pending.agent == id && pending.kind() == kind && Some(pending.revision) == revision
        }) else {
            // Esc or retargeting abandoned the UI intent, not the query.
            return;
        };
        if !self.picker_draft_is_current(&pending) {
            return;
        }
        let (leader_scope, query) = match pending.intent {
            PickerIntent::LeaderModel(scope) if self.can_show_leader_model() => {
                (Some(scope), String::new())
            }
            PickerIntent::Bare(_, query) if self.can_show_picker() => (None, query),
            PickerIntent::Slash(_) if self.can_show_picker() => (
                None,
                kind.query_from_draft(&self.editor.text())
                    .unwrap_or_default(),
            ),
            _ => return,
        };
        match result {
            Ok(models) => {
                let mut picker = Picker::new(id.clone(), kind, models, query, self.editor_revision);
                if let super::PickerTarget::Chat {
                    leader_scope: scope,
                    ..
                } = &mut picker.target
                {
                    *scope = leader_scope;
                }
                if picker.all_options.is_empty() {
                    match kind {
                        PickerKind::Model => self.operation_issue(
                            RecoveryOrigin::ModelScope(id),
                            Severity::Warning,
                            "No Pi scoped models; configure enabledModels in Pi",
                            "Set enabledModels in Pi settings, then relaunch this agent so Pi resolves its model scope again.",
                        ),
                        PickerKind::Thinking => self.notice(Severity::Warning, NO_THINKING_LEVELS),
                    }
                } else {
                    self.popup.picker = Some(picker);
                }
            }
            Err(error) if kind == PickerKind::Model => {
                let name = self.agent_name(&id);
                self.operation_issue(
                    RecoveryOrigin::ModelScope(id),
                    Severity::Error,
                    format!("Model picker unavailable for {name}"),
                    error,
                );
            }
            Err(error) => self.report(Err(error)),
        }
    }

    /// Switches the composer to the selected agent. Keep the whole editor
    /// with its draft so undo cannot pull another agent's text into this pane.
    pub(super) fn sync_editor_agent(&mut self) {
        let topic = self.topic_id().cloned();
        if self.editor_agent == self.selected && self.bound_topic() == topic.as_ref() {
            return;
        }
        let agent_changed = self.editor_agent != self.selected;
        if agent_changed {
            self.desk_agent_changed();
        }
        if let Some(previous) = self.editor_agent.as_ref()
            && let Some(root) = self.director_root_for(previous)
        {
            self.root_selection.insert(root, previous.clone());
        }
        // Retargeting ends this composer visit, even for an A → B → A round trip.
        self.dismiss_pickers();
        self.popup.deferred_slash = None;
        if topic.is_some() || self.bound_topic().is_some() {
            self.dismiss_panel();
        }
        if let Some(leader) = &mut self.leader {
            leader.stash_target = None;
        }

        let was_unbound = self.editor_agent.is_none();
        self.editor.finish_edit();
        let stored_topic = self.store_bound_topic_draft();
        if let Some(previous) = self.editor_agent.take()
            && !stored_topic
        {
            self.leave_attachment_chat(&previous);
            self.drafts.insert(
                previous,
                AgentDraft {
                    editor: std::mem::take(&mut self.editor),
                    revision: self.editor_revision,
                },
            );
        }

        if let Some(topic) = self.topic_id().cloned() {
            self.restore_target_topic_draft(topic);
        } else if let Some(next) = self.selected.clone() {
            if let Some(draft) = self.drafts.remove(&next) {
                self.editor = draft.editor;
                self.editor_revision = draft.revision;
            } else if !was_unbound {
                self.editor_revision = 0;
            }
        } else {
            self.editor = Default::default();
            self.editor_revision = 0;
        }
        self.editor_agent = self.selected.clone();
        self.request_catalog();
        if agent_changed {
            self.refresh_visible_desk_updates();
        }
        self.dirty = true;
    }

    pub(super) fn clear_sent_draft(&mut self, id: &AgentId, revision: u64) {
        if self.has_attachment_refs(id) || self.attachment_check_exists(id) {
            return;
        }
        self.forget_empty_attachment_draft(id);
        self.clear_chat_revision(id, revision);
    }

    pub(super) fn clear_chat_revision(&mut self, id: &AgentId, revision: u64) {
        if self.editor_agent.as_ref() == Some(id) && self.bound_topic().is_none() {
            if self.editor_revision == revision {
                // Keep the mode: a late reply must not undo an Esc pressed
                // while this send was in flight.
                self.editor.set_text("");
                self.editor_revision += 1;
            }
        } else if let Some(draft) = self.drafts.get_mut(id)
            && draft.revision == revision
        {
            draft.editor.set_text("");
            draft.revision += 1;
        }
    }

    /// The receipt confirms these texts were removed from the queue, not
    /// which writer handled the request. Keep the text out of drafts after a
    /// conversation change. Returns whether an Issue was recorded.
    pub(super) fn previous_queue_receipt(
        &mut self,
        id: &AgentId,
        operation: &'static str,
        receipt: InterruptResult,
    ) -> bool {
        self.queue_receipt_issue(
            id,
            operation,
            receipt,
            format!("Historical {operation} receipt · see Issues"),
            format!("Conversation changed while {operation} for {} was pending. Queue receipt kept locally; no draft changed.", self.agent_name(id)),
        )
    }

    fn queue_receipt_issue(
        &mut self,
        id: &AgentId,
        operation: &'static str,
        receipt: InterruptResult,
        headline: String,
        mut detail: String,
    ) -> bool {
        use std::fmt::Write as _;

        if receipt.cleared.is_empty()
            && receipt.native_queue_warning.is_none()
            && receipt.held_queue_warning.is_none()
        {
            return false;
        }
        if let Some(reason) = receipt.native_queue_warning {
            let _ = write!(detail, "\n\nNative queue: {reason}");
        }
        if let Some(reason) = receipt.held_queue_warning {
            let _ = write!(
                detail,
                "\n\nReceipt reports compaction input still held: {reason}"
            );
        }
        for (index, text) in receipt.cleared.iter().enumerate() {
            let _ = write!(detail, "\n\nReturned message {}:\n", index + 1);
            // Make controls visible instead of losing them in Issue display sanitization.
            if text
                .chars()
                .any(|ch| ch != '\n' && crate::literal::inline_control(ch))
            {
                let _ = write!(detail, "{text:?}");
            } else {
                detail.push_str(text);
            }
        }
        self.operation_issue(
            RecoveryOrigin::Mutation(operation, id.clone()),
            Severity::Warning,
            headline,
            detail,
        );
        true
    }

    /// Restore only the confirmed subset. A partial receipt already has a
    /// warning; don't replace it with a routine success or an empty-queue claim.
    pub(super) fn queue_receipt(
        &mut self,
        id: &AgentId,
        operation: &'static str,
        receipt: InterruptResult,
    ) -> Option<usize> {
        if !receipt.cleared.is_empty()
            && (self.has_attachment_refs(id) || self.attachment_check_exists(id))
        {
            self.queue_receipt_issue(
                id,
                operation,
                receipt,
                "Returned input in Issues · attachment draft kept".into(),
                format!("Queue input returned for {}. It has no attachment identity and was not merged into the draft.", self.agent_name(id)),
            );
            return None;
        }
        let returned = self.restore_queue(id, receipt.cleared);
        let mut warnings = Vec::new();
        if let Some(reason) = receipt.native_queue_warning {
            warnings.push(reason);
        }
        if let Some(reason) = receipt.held_queue_warning {
            warnings.push(format!("compaction input still held: {reason}"));
        }
        if warnings.is_empty() {
            return Some(returned);
        }
        self.operation_issue(
            RecoveryOrigin::Mutation(operation, id.clone()),
            Severity::Warning,
            format!(
                "{}: restored {returned} queued message(s); others omitted",
                self.agent_name(id)
            ),
            warnings.join("; "),
        );
        None
    }

    /// Prepend returned texts to the originating agent's draft.
    fn restore_queue(&mut self, id: &AgentId, cleared: Vec<String>) -> usize {
        if cleared.is_empty() {
            return 0;
        }

        let (editor, revision) =
            if self.editor_agent.as_ref() == Some(id) && self.bound_topic().is_none() {
                (&mut self.editor, &mut self.editor_revision)
            } else {
                let draft = self.drafts.entry(id.clone()).or_default();
                (&mut draft.editor, &mut draft.revision)
            };
        // As in Pi: the queued messages first, then whatever was being typed.
        let draft = editor.text();
        let mut restored = cleared.join("\n\n");
        if !draft.trim().is_empty() {
            restored.push_str("\n\n");
            restored.push_str(&draft);
        }
        editor.set_text(&restored);
        *revision += 1;
        self.dirty = true;
        cleared.len()
    }
}
