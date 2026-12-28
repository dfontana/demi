//! Actor-time command admission. Server caller authority, launch reservation,
//! and the receipts for admitted operations are separate decisions.

use super::{AGENT_STOPPING, Actor, AttachBeginError, Cmd, DIRECTOR_ATTACH_REFUSAL, reply_error};
use crate::attach::Lease;
use crate::registry::AgentRecord;
use demi_adapters::driver::Idle;
use demi_protocol::agent::{Lifecycle, Role, RunStatus};
use demi_protocol::attach::LeaseState;
use demi_protocol::control::AgentCommand;
use demi_protocol::daemon::StopMode;
use std::sync::atomic::Ordering;
use tokio::sync::oneshot;

pub(super) const ATTACH_LEASE_REFUSAL: &str = "attach lease owns the session";
const PANEL_REFUSAL: &str = "panel job in progress or outcome unknown";
const PANEL_STOP_REFUSAL: &str =
    "panel job in progress or outcome unknown; settle or stop its writer";

#[derive(Clone, Copy)]
pub(super) enum AttachGate {
    Allow,
    // While a default attach waits, answer native dialogs or interrupt them
    // and the active turn. Neither operation may cross the stdin cutoff.
    WhileWaiting,
    Refuse(&'static str),
    BuiltinCommands,
    PanelUnavailable,
}

#[derive(Clone, Copy)]
enum PanelGate {
    Allow,
    Refuse(&'static str),
    Repair,
}

#[derive(Clone, Copy)]
enum TreeCheck {
    Resume,
    Interrupt,
    Compact,
    Park,
    Unpark,
}

#[derive(Clone, Copy)]
enum TreeGate {
    Unsupported,
    Optional(TreeCheck),
    Required(TreeCheck),
}

pub(super) struct Policy {
    pub(super) attach: AttachGate,
    panel: PanelGate,
    tree: TreeGate,
    passive: bool,
}

impl Policy {
    fn new(attach: AttachGate, panel: PanelGate, tree: TreeGate) -> Self {
        Self {
            attach,
            panel,
            tree,
            passive: false,
        }
    }

    fn passive(mut self) -> Self {
        self.passive = true;
        self
    }
}

impl Cmd {
    /// Every operation declares both fences and its guarded lifecycle access
    /// here. In particular, plain Park is not idle Tree Park, and plain
    /// repair Resume cannot use the Tree path.
    pub(super) fn policy(&self) -> Policy {
        use TreeGate::{Optional, Required, Unsupported};
        let lease = AttachGate::Refuse(ATTACH_LEASE_REFUSAL);
        let fenced = PanelGate::Refuse(PANEL_REFUSAL);
        let settle_writer = PanelGate::Refuse(PANEL_STOP_REFUSAL);
        use AttachGate::{Allow, WhileWaiting};
        let panel_ok = PanelGate::Allow;
        match self {
            // A trusted launch reservation is executed before either fence.
            Self::Admitted { .. } | Self::AdmittedOpening { .. } => {
                Policy::new(Allow, panel_ok, Unsupported)
            }
            // Panel dispatch itself considers the fence according to query kind.
            Self::Panel { .. } => {
                Policy::new(AttachGate::PanelUnavailable, panel_ok, Unsupported).passive()
            }
            Self::Transcript { .. } => Policy::new(Allow, panel_ok, Unsupported).passive(),
            Self::BeginAttachments { .. } => Policy::new(lease, fenced, Unsupported).passive(),
            // Fresh reads a committed receipt even under a later lease or
            // panel intent, then checks both live and durable fences itself.
            Self::Fresh { .. } => Policy::new(Allow, panel_ok, Unsupported),
            Self::AttachBegin { .. } => Policy::new(Allow, settle_writer, Unsupported),
            Self::AttachEnd { .. } | Self::AttachRelease { .. } => {
                Policy::new(Allow, panel_ok, Unsupported)
            }
            Self::Commands { .. } => {
                Policy::new(AttachGate::BuiltinCommands, panel_ok, Unsupported)
            }
            Self::Models { .. } | Self::Remove { .. } => Policy::new(lease, panel_ok, Unsupported),
            Self::Stop {
                mode: StopMode::Kill,
                ..
            } => Policy::new(lease, panel_ok, Unsupported),
            Self::Stop {
                mode: StopMode::Park,
                ..
            } => Policy::new(lease, settle_writer, Optional(TreeCheck::Park)),
            Self::Resume { repair: true, .. } => Policy::new(lease, PanelGate::Repair, Unsupported),
            Self::Resume { repair: false, .. } => {
                Policy::new(lease, fenced, Optional(TreeCheck::Resume))
            }
            Self::Unpark { .. } => Policy::new(lease, fenced, Required(TreeCheck::Unpark)),
            Self::Interrupt { .. } => {
                Policy::new(WhileWaiting, fenced, Optional(TreeCheck::Interrupt))
            }
            Self::Compact { .. } => Policy::new(lease, fenced, Optional(TreeCheck::Compact)),
            Self::Respond { .. } => Policy::new(WhileWaiting, fenced, Unsupported),
            Self::RetireDirector { .. } => Policy::new(
                AttachGate::Refuse(DIRECTOR_ATTACH_REFUSAL),
                fenced,
                Unsupported,
            ),
            Self::Send { .. }
            | Self::ReplyHandoff { .. }
            | Self::SendAttachments { .. }
            | Self::ArtifactFeedback { .. }
            | Self::SendTopic { .. }
            | Self::SendDirectorTopic { .. }
            | Self::Dequeue { .. }
            | Self::RecoverHeld { .. }
            | Self::Configure { .. }
            | Self::Control { .. }
            | Self::Deliver { .. } => Policy::new(lease, fenced, Unsupported),
            Self::Rpc { .. } => unreachable!("unwrap the RPC envelope before command admission"),
        }
    }

    /// Consume only commands answered by the lease gate. Bypasses retain
    /// their sender and payload for ordinary command handling.
    pub(super) fn admit_attach(
        self,
        gate: AttachGate,
        lease: Option<&Lease>,
        attach_closed: bool,
        rejected: &mut Option<oneshot::Sender<AdmissionRejection>>,
        builtin_commands: impl FnOnce() -> Vec<AgentCommand>,
    ) -> Option<Self> {
        let Some(lease) = lease.filter(|lease| lease.active()) else {
            return Some(self);
        };
        match gate {
            AttachGate::Allow => return Some(self),
            AttachGate::WhileWaiting
                if !attach_closed && lease.status.state == LeaseState::Releasing =>
            {
                return Some(self);
            }
            AttachGate::WhileWaiting => self.reject(ATTACH_LEASE_REFUSAL, rejected),
            AttachGate::Refuse(reason) => self.reject(reason, rejected),
            AttachGate::BuiltinCommands => {
                let Self::Commands { reply } = self else {
                    unreachable!()
                };
                let _ = reply.send(Ok(builtin_commands()));
            }
            AttachGate::PanelUnavailable => {
                let Self::Panel { query, .. } = self else {
                    unreachable!()
                };
                query.reply.send(crate::panel::refused(
                    demi_protocol::panel::PanelRefusal::Unavailable,
                ));
            }
        }
        None
    }

    fn reject(
        self,
        reason: &'static str,
        rejected: &mut Option<oneshot::Sender<AdmissionRejection>>,
    ) {
        // Attach Begin already has a typed no-admission reply and its own RPC code.
        if let Self::AttachBegin { reply, .. } = self {
            let _ = reply.send(Err(AttachBeginError::NotAdmitted(reason.into())));
            return;
        }
        if let Some(rejected) = rejected.take() {
            // The caller sees proof only if it receives this value, never on
            // receipt failure or if a handler returns a matching string.
            let _ = rejected.send(AdmissionRejection::Refused(reason));
            return;
        }
        // In-daemon raw commands use their existing replies. These arms route
        // a decision to differently typed replies; policy is above.
        match self {
            Self::Send { reply, .. }
            | Self::ReplyHandoff { reply, .. }
            | Self::ArtifactFeedback { reply, .. } => reply_error(reply, reason),
            Self::BeginAttachments { reply, .. } => reply_error(reply, reason),
            Self::SendAttachments { reply, .. } => {
                let _ = reply.send(Err(super::AttachmentSendError::Refused(reason.into())));
            }
            Self::SendTopic { reply, .. } | Self::SendDirectorTopic { reply, .. } => {
                let _ = reply.send(Err(super::topics::TopicSendError::Refused(reason.into())));
            }
            Self::Interrupt { reply, .. } | Self::Dequeue { reply } => reply_error(reply, reason),
            Self::Fresh { reply, .. } => {
                let _ = reply.send(Err(super::FreshError::Refused(reason.into())));
            }
            Self::RecoverHeld { reply, .. } => {
                let _ = reply.send(Err(reason.into()));
            }
            Self::Deliver { reply, .. }
            | Self::RetireDirector { reply }
            | Self::Respond { reply, .. }
            | Self::Stop { reply, .. } => reply_error(reply, reason),
            Self::Resume { reply, .. } => {
                let _ = reply.send(Err(crate::recovery::ResumeError::Refused(reason.into())));
            }
            Self::Remove { reply, .. } => reply_error(reply, reason),
            Self::Unpark { reply } => reply_error(reply, reason),
            Self::Compact { reply, .. } => reply_error(reply, reason),
            Self::Configure { reply, .. } => reply_error(reply, reason),
            Self::Models { reply } => reply_error(reply, reason),
            Self::Control { reply, .. } => reply_error(reply, reason),
            _ => unreachable!("no untyped refusal reply for this operation"),
        }
    }
}

/// A lifecycle check can prove a refusal, but a failed lookup cannot.
#[derive(Debug, thiserror::Error)]
pub(super) enum LifecycleGateError {
    #[error("{0}")]
    Refused(&'static str),
    #[error("{0}")]
    Lookup(String),
}

/// Proof sent by the admission gates before an operation can take effect.
/// Never sent from the admitted handler's receipt or transport paths.
#[derive(Debug, PartialEq, Eq)]
pub enum AdmissionRejection {
    Skipped(&'static str),
    Refused(&'static str),
    SendBlockedByCompaction,
}

impl Actor {
    fn check_handoff(
        &self,
        params: &demi_protocol::project::HandoffReplyParams,
    ) -> Result<(), &'static str> {
        use demi_protocol::authority::ProjectHandler;
        let changed = "handoff changed or no longer pending; check Inbox again";
        let item = self
            .d
            .reg
            .blocked_handoff(&self.id)
            .map_err(|_| "cannot verify this handoff")?
            .ok_or(changed)?;
        if item.target != params.target || self.d.deliveries.handling(&item.target) {
            return Err(changed);
        }
        if item.private && item.target.authority.handler != ProjectHandler::Owner {
            return Err("take this project before replying to its private handoff");
        }
        if params.text.trim().is_empty() || params.text.trim_start().starts_with('/') {
            return Err("reply with a message, not a blank or slash command");
        }
        let runtime = self.runtime();
        let idle = match self.record().map_err(|_| changed)?.lifecycle {
            Lifecycle::Running => {
                self.rpc_live.load(Ordering::Relaxed)
                    && !runtime.writer_in_transition()
                    && runtime.ready_for_new_turn()
                    && !runtime.compaction_blocks_live_send()
            }
            Lifecycle::Parked { .. } => self.conn.is_none() && self.launch != 0,
            _ => false,
        };
        if !idle
            || !self
                .d
                .reg
                .held_prompts(&self.id)
                .is_ok_and(|h| h.is_empty())
        {
            return Err("lead not ready for a new message; open the lead to check");
        }
        Ok(())
    }

    pub(super) fn panel_fenced(&self) -> bool {
        crate::panel::fenced(&self.d, &self.id).unwrap_or(true)
    }

    pub(super) async fn command(&mut self, envelope: Cmd) {
        let (c, guarded, rejected) = match envelope {
            Cmd::Rpc {
                command,
                require_eligible,
                rejected,
            } => (*command, require_eligible, Some(rejected)),
            c => (c, false, None),
        };
        let policy = c.policy();
        if guarded && let Some(reason) = self.tree_ineligibility(policy.tree) {
            let _ = rejected
                .expect("Tree operations enter through the RPC envelope")
                .send(AdmissionRejection::Skipped(reason));
            return;
        }
        use super::launch::LaunchPrompts;
        let (intent, boundary, prompts) = match c {
            Cmd::Admitted { intent, boundary } => (Some(intent), boundary, LaunchPrompts::All),
            Cmd::AdmittedOpening { seq, boundary } => {
                let claimed = {
                    let _gate = self.d.admission.lock().unwrap();
                    if self.d.closing() {
                        return;
                    }
                    self.d.reg.claim_opening(&self.id, seq)
                };
                let intent = match claimed {
                    Ok(intent) => intent,
                    // No committed claim means Stop/reconcile can still hold the input.
                    Err(e) => {
                        eprintln!("demid: {}: could not claim project opening: {e}", self.id);
                        return;
                    }
                };
                (intent, boundary, LaunchPrompts::Opening)
            }
            c => return self.command_admitted(c, policy, guarded, rejected).await,
        };
        if let Some(intent) = intent {
            self.launch_coordination = boundary;
            if let Err(e) = self.execute_launch(intent, prompts).await {
                self.fail(e);
            }
        }
    }

    async fn command_admitted(
        &mut self,
        c: Cmd,
        policy: Policy,
        guarded: bool,
        mut rejected: Option<oneshot::Sender<AdmissionRejection>>,
    ) {
        // Even refused control work breaks continuous idleness; a Tree skip
        // or passive transcript/panel traffic does not.
        if !policy.passive {
            self.idle_since = None;
        }
        let Some(c) = c.admit_attach(
            policy.attach,
            self.attach.lease.as_ref(),
            self.attach.closed,
            &mut rejected,
            || self.d.cfg.harness.builtin_commands(),
        ) else {
            return;
        };
        let fenced = self.panel_fenced();
        if fenced
            && let Some(reason) = match policy.panel {
                PanelGate::Allow => None,
                PanelGate::Refuse(reason) => Some(reason),
                PanelGate::Repair
                    if self.conn.is_none()
                        && crate::panel::repairable(&self.d, &self.id, self.launch) =>
                {
                    None
                }
                PanelGate::Repair => Some(PANEL_REFUSAL),
            }
        {
            c.reject(reason, &mut rejected);
            return;
        }
        if !guarded && matches!(policy.tree, TreeGate::Required(_)) {
            c.reject("unpark requires Tree eligibility", &mut rejected);
            return;
        }
        // /new can finish while a writer control for the old conversation is
        // waiting in this mailbox. Refuse before touching the replacement.
        let writer_control = match &c {
            Cmd::Stop {
                conversation_generation: Some(expected),
                ..
            } => Some((
                *expected,
                "conversation changed or could not be verified; review the current agent before stopping",
            )),
            Cmd::Interrupt {
                conversation_generation: Some(expected),
                ..
            }
            | Cmd::Compact {
                conversation_generation: Some(expected),
                ..
            }
            | Cmd::Configure {
                conversation_generation: Some(expected),
                ..
            }
            | Cmd::Control {
                conversation_generation: Some(expected),
                ..
            } => Some((
                *expected,
                "conversation changed or could not be verified; review the current conversation",
            )),
            _ => None,
        };
        if let Some((expected, reason)) = writer_control
            && !self
                .d
                .reg
                .conversation(&self.id)
                .is_ok_and(|conversation| conversation.generation == expected)
        {
            c.reject(reason, &mut rejected);
            return;
        }
        // The TUI may have dispatched its old General or discussion draft
        // while another owner's /new was closing this actor's previous Pi.
        // Check in mailbox order, before reserving an operation or a prompt.
        let generation = match &c {
            Cmd::Send {
                conversation_generation,
                ..
            } => *conversation_generation,
            Cmd::BeginAttachments { params, .. } => Some(params.conversation_generation),
            Cmd::SendAttachments { params, .. } => Some(params.conversation_generation),
            Cmd::SendTopic { params, .. } => params.conversation_generation,
            Cmd::SendDirectorTopic { params, .. } => params.conversation_generation,
            _ => None,
        };
        if let Some(expected) = generation
            && !self
                .d
                .reg
                .conversation(&self.id)
                .is_ok_and(|c| c.generation == expected)
        {
            let reason = match &c {
                Cmd::BeginAttachments { .. } | Cmd::SendAttachments { .. } => {
                    "Attachment conversation changed or unavailable"
                }
                _ => {
                    "conversation changed or could not be verified; review the draft before sending"
                }
            };
            c.reject(reason, &mut rejected);
            return;
        }
        if let Cmd::BeginAttachments { params, .. } = &c
            && (params.draft.id != self.id
                || params.writer_launch != self.launch
                || self.runtime().writer_in_transition()
                || !self.attachment_writer_ready())
        {
            c.reject(
                "Attachment writer changed; drop the files again",
                &mut rejected,
            );
            return;
        }
        // A new owner message, not a native answer. Check the live, exact
        // settlement in mailbox order. Never let this gesture resume a lost
        // turn, drain held input, or join work which started after review.
        let c = if let Cmd::ReplyHandoff { ref params, .. } = c {
            if let Err(reason) = self.check_handoff(params) {
                c.reject(reason, &mut rejected);
                return;
            }
            let Cmd::ReplyHandoff { params, reply } = c else {
                unreachable!()
            };
            Cmd::Send {
                conversation_generation: None,
                fenced_human: true,
                text: params.text,
                mode: demi_protocol::daemon::SendMode::Auto,
                origin: demi_protocol::meta::Origin::Human,
                reply,
            }
        } else {
            c
        };
        if matches!(c, Cmd::ArtifactFeedback { .. }) {
            // Browser submission cannot resume stopped work or release unrelated
            // held input. Check here, after any earlier mailbox commands ran.
            let ready = self.record().is_ok_and(|record| {
                matches!(
                    record.lifecycle,
                    Lifecycle::Running | Lifecycle::Parked { .. }
                )
            });
            let clean = self
                .d
                .reg
                .held_prompts(&self.id)
                .is_ok_and(|held| held.len() == self.compaction_queued);
            if !ready || !clean {
                c.reject("review needs attention in Demi", &mut rejected);
                return;
            }
            // The durable compaction queue is for owner input. A browser
            // review can be tried explicitly after this writer is ready.
            if self.conn.is_some() && self.runtime().compaction_blocks_live_send() {
                c.reject("review is held while the agent compacts", &mut rejected);
                return;
            }
        }
        if matches!(
            c,
            Cmd::Send {
                origin: demi_protocol::meta::Origin::Human,
                ..
            } | Cmd::ArtifactFeedback { .. }
        ) {
            let fenced_human = matches!(
                c,
                Cmd::Send {
                    fenced_human: true,
                    ..
                }
            );
            let pending = self
                .d
                .reg
                .owner_decision_pending(&self.id)
                .and_then(|pending| {
                    // A request can open after socket admission. The existing
                    // Owner gate covers the whole owner-held branch; reviewed
                    // delegated Send must at least recheck its exact recipient.
                    if pending || !fenced_human {
                        Ok(pending)
                    } else if self.runtime().native_dialog {
                        Ok(true)
                    } else {
                        self.d.reg.target_decision_pending(&self.id)
                    }
                });
            match pending {
                Ok(false) => {}
                Ok(true) => {
                    c.reject(
                        "resolve the outstanding owner decision before sending",
                        &mut rejected,
                    );
                    return;
                }
                Err(e) => {
                    eprintln!("demid: {}: cannot verify project decisions: {e}", self.id);
                    c.reject("cannot verify outstanding project decisions", &mut rejected);
                    return;
                }
            }
        }
        // Plain lifecycle commands don't go through the Tree check. Give
        // their known early refusals proof here, after both writer fences.
        match c {
            Cmd::Stop {
                mode: mode @ StopMode::Park,
                conversation_generation,
                reply,
            } if !guarded => match self.park_role_gate() {
                Ok(()) => {
                    drop(rejected);
                    self.park_admitted(reply).await;
                }
                Err(LifecycleGateError::Refused(reason)) => {
                    Cmd::Stop {
                        mode,
                        conversation_generation,
                        reply,
                    }
                    .reject(reason, &mut rejected);
                }
                Err(LifecycleGateError::Lookup(error)) => reply_error(reply, error),
            },
            Cmd::Resume {
                owner,
                repair,
                confirm,
                reply,
            } if !guarded => match self.resume_target(owner) {
                Ok(record) => {
                    drop(rejected);
                    let _ = reply.send(
                        self.resume_admitted(&record, repair, confirm.as_ref())
                            .await,
                    );
                }
                Err(LifecycleGateError::Refused(reason)) => {
                    Cmd::Resume {
                        owner,
                        repair,
                        confirm,
                        reply,
                    }
                    .reject(reason, &mut rejected);
                }
                Err(LifecycleGateError::Lookup(error)) => {
                    let _ = reply.send(Err(crate::recovery::ResumeError::Refused(error)));
                }
            },
            c => self.run_command(c, guarded, fenced, rejected).await,
        }
    }

    pub(super) fn park_role_gate(&self) -> Result<(), LifecycleGateError> {
        let record = self.record().map_err(LifecycleGateError::Lookup)?;
        if record.role == Role::Director {
            return Err(LifecycleGateError::Refused(
                "directors never park; use `demi agent stop --kill <director>` only when you intend to stop one",
            ));
        }
        Ok(())
    }

    pub(super) fn resume_target(&self, owner: bool) -> Result<AgentRecord, LifecycleGateError> {
        if self.conn.is_some() {
            // A rate-limit stop shows `stopped` before Pi has exited.
            return Err(LifecycleGateError::Refused(if self.stopping.is_some() {
                AGENT_STOPPING
            } else {
                "the agent is running"
            }));
        }
        let record = self.record().map_err(LifecycleGateError::Lookup)?;
        if matches!(
            record.lifecycle,
            Lifecycle::Attached | Lifecycle::Queued | Lifecycle::Starting
        ) {
            return Err(LifecycleGateError::Refused("the agent is not stopped"));
        }
        // Even a promptless Resume claims held input. Check in mailbox order:
        // a Stop or failed launch ahead of us can have just held the opening.
        if !owner
            && self
                .d
                .reg
                .held_prompts(&self.id)
                .map_err(LifecycleGateError::Lookup)?
                .iter()
                .any(|p| p.files.is_some())
        {
            return Err(LifecycleGateError::Refused(
                "Only the owner can release held project files",
            ));
        }
        Ok(record)
    }

    fn tree_ineligibility(&self, gate: TreeGate) -> Option<&'static str> {
        let check = match gate {
            TreeGate::Optional(check) | TreeGate::Required(check) => check,
            TreeGate::Unsupported => return Some("not a guarded Tree operation"),
        };
        let runtime = self.runtime();
        if self.d.closing() || runtime.writer_in_transition() {
            return Some("agent is stopping or changing writers");
        }
        let Ok(record) = self.record() else {
            return Some("agent is no longer registered");
        };
        match check {
            TreeCheck::Resume => {
                return (self.conn.is_some() || !record.lifecycle.eligible_for_bulk_resume())
                    .then_some(
                        "agent is no longer interrupted or rate-limited with no live writer",
                    );
            }
            TreeCheck::Unpark => return self.tree_unpark_ineligibility(&record),
            _ => {}
        }
        if record.lifecycle != Lifecycle::Running
            || self.conn.is_none()
            || !self.rpc_live.load(Ordering::Relaxed)
        {
            return Some("agent has no live headless writer");
        }
        if runtime.compacting {
            return Some("agent is compacting");
        }
        match check {
            TreeCheck::Interrupt => (!runtime.tree_interruptible())
                .then_some("agent has no active turn or native input"),
            TreeCheck::Compact => (runtime.status != RunStatus::Idle
                || runtime.compaction_queued
                || !runtime.new_turn_barriers_clear())
            .then_some("agent is not live and idle with input barriers clear"),
            TreeCheck::Park => self.tree_park_ineligibility(&record),
            TreeCheck::Resume | TreeCheck::Unpark => unreachable!(),
        }
    }

    fn tree_park_ineligibility(&self, record: &AgentRecord) -> Option<&'static str> {
        if record.role != Role::Worker {
            Some("directors never park")
        } else if self.panel_fenced() {
            Some(PANEL_REFUSAL)
        } else if !self.pending_prompts.is_empty() {
            Some("agent has pending input")
        } else {
            match self.auto_park_idle() {
                Some(Idle::Confirmed) => None,
                Some(_) => Some("harness has not confirmed idle; wait for it to settle"),
                None => Some("agent is not settled idle with input and delivery barriers clear"),
            }
        }
    }

    fn tree_unpark_ineligibility(&self, rec: &AgentRecord) -> Option<&'static str> {
        if !matches!(rec.lifecycle, Lifecycle::Parked { .. })
            || rec.role != Role::Worker
            || self.conn.is_some()
            || self.rpc_live.load(Ordering::Relaxed)
        {
            return Some("agent is not parked without a live writer");
        }
        // A native Park can cancel a first dispatch while it waits for
        // admission. Send/Resume still owe spec.task at launch zero. Never
        // advance that generation with an empty launch intent.
        if self.launch == 0 {
            return Some(if rec.spec.task.is_some() {
                "agent has not launched its original task; use Send or Resume"
            } else {
                "agent has not launched a session; use Send or Resume"
            });
        }
        if !matches!(self.d.reg.lease(&self.id), Ok(lease) if lease.as_ref().is_none_or(|lease| !lease.active()))
            || !matches!(self.d.writer_busy(&self.id), Ok(false))
        {
            return Some("session writer or attach lease has not been proved clear");
        }
        if self.panel_fenced() {
            return Some(PANEL_REFUSAL);
        }
        if !matches!(self.d.reg.open_requests(Some(&self.id)), Ok(requests) if requests.is_empty())
            || !matches!(self.d.reg.has_pending_delivery(&self.id), Ok(false))
        {
            return Some(
                "agent has open requests or pending external delivery, or they could not be checked",
            );
        }
        None
    }
}

#[cfg(test)]
#[tokio::test]
async fn external_review_compaction_refusal_is_no_effect_and_owner_queue_still_works() {
    use crate::agent::connected_actor::ConnectedActor;
    use demi_protocol::daemon::{Disposition, SendMode};
    use demi_protocol::envelope::format_external_review;
    use demi_protocol::meta::Origin;

    let mut w = ConnectedActor::new("review-during-compaction");
    w.actor.status = RunStatus::Compacting;
    let text = format_external_review("report", 1, "{}");
    let (reply, receipt) = oneshot::channel();
    let (rejected, rejection) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::ArtifactFeedback {
                revision: None,
                text: text.clone(),
                reply,
            }),
            require_eligible: false,
            rejected,
        })
        .await;
    assert!(
        matches!(rejection.await.unwrap(), AdmissionRejection::Refused(reason) if reason.contains("compacts"))
    );
    assert!(receipt.await.is_err());
    assert!(w.actor.d.reg.held_prompts(&w.actor.id).unwrap().is_empty());
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());

    // Identical text from ordinary Send still uses the established owner queue.
    let (reply, receipt) = oneshot::channel();
    let (rejected, rejection) = oneshot::channel();
    w.actor
        .command(Cmd::Rpc {
            command: Box::new(Cmd::Send {
                conversation_generation: None,
                fenced_human: false,
                text: text.clone(),
                mode: SendMode::FollowUp,
                origin: Origin::Human,
                reply,
            }),
            require_eligible: false,
            rejected,
        })
        .await;
    assert!(rejection.await.is_err());
    assert_eq!(receipt.await.unwrap().unwrap(), Disposition::Queued);
    let held = w.actor.d.reg.held_prompts(&w.actor.id).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].text, text);
}

#[cfg(test)]
#[tokio::test]
async fn fenced_human_send_rechecks_late_target_decision_without_changing_legacy_send() {
    use crate::agent::connected_actor::ConnectedActor;
    use crate::daemon::test_support::{director_record, question, record};
    use demi_protocol::daemon::SendMode;
    use demi_protocol::meta::Origin;

    let director = director_record("director".into());
    let mut lead = record("delegated".into());
    lead.parent_id = Some(director.id.clone());
    let mut w = ConnectedActor::for_agent(lead);
    w.actor.d.reg.insert_agent(&director).unwrap();
    let make_send = |fenced_human| {
        let (reply, receipt) = oneshot::channel();
        let (rejected, rejection) = oneshot::channel();
        let command = Cmd::Rpc {
            command: Box::new(Cmd::Send {
                conversation_generation: None,
                fenced_human,
                text: "do separate work".into(),
                mode: SendMode::FollowUp,
                origin: Origin::Human,
                reply,
            }),
            require_eligible: false,
            rejected,
        };
        (command, receipt, rejection)
    };
    let (admitted, receipt, rejection) = make_send(true);
    // Model a delegated writer opening a decision between the admitted RPC
    // entering the mailbox and the actor checking its input preconditions.
    let request = question("opened-after-admission", &w.actor.id, 1);
    w.actor
        .d
        .reg
        .open_request(&request, w.actor.launch)
        .unwrap();
    w.actor.command(admitted).await;
    assert!(
        matches!(rejection.await.unwrap(), AdmissionRejection::Refused(reason) if reason.contains("outstanding owner decision"))
    );
    assert!(receipt.await.is_err());
    assert!(w.actor.d.reg.claim_request_answer(&request.id).unwrap());
    let (admitted, receipt, rejection) = make_send(true);
    w.actor.command(admitted).await;
    assert!(
        matches!(rejection.await.unwrap(), AdmissionRejection::Refused(reason) if reason.contains("outstanding owner decision"))
    );
    assert!(receipt.await.is_err());
    assert!(w.encoded.lock().unwrap().is_empty());
    assert!(crate::journal::read_log(&w.journal, 0).unwrap().is_empty());

    // Older unfenced inputs retain their legacy steer/follow-up semantics.
    w.actor
        .d
        .reg
        .finish_request_answer(&request.id, false)
        .unwrap();
    let (legacy, _receipt, rejection) = make_send(false);
    w.actor.command(legacy).await;
    assert!(rejection.await.is_err());
    assert_eq!(w.stdin_write().await, "line-0\n");
}
