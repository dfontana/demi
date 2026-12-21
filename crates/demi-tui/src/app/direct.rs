//! Owner project authority. Viewing a branch is not authority to write to it.
//! Only a correlated daemon receipt can finish a transfer; refreshing is a read.
use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseEventKind};
use demi_protocol::{
    agent::Role,
    authority::{
        AuthorityFence, HandbackQuietParams, ProjectAuthority, ProjectAuthorityParams,
        ProjectAuthorityResult, ProjectHandler, ReturnNoteStatus, TakeArchiveParams, TakeParams,
        TransferDisposition, TransferReceipt,
    },
    ids::{AgentId, RequestId},
};
use demi_render::theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{
    App, Focus, InputOwner, OperationError, OperationResult, Submission,
    board::safe_inline,
    message::{RecoveryOrigin, Severity},
    surface,
    tree::row_forest,
};
use crate::{operation_id, worker::Work};

#[cfg(test)]
#[path = "direct_tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct DirectWork {
    pub(super) supported: bool,
    pub(super) fresh: bool,
    pub(super) quiet_supported: bool,
    pub(super) quiet_take_supported: bool,
    pub(super) live_supported: bool,
    last_painted_width: u16,
    sequence: u64,
    epoch: u64,
    due: Option<ReadAuthority>,
    answer_baseline: Option<AnswerBaseline>,
    send_baseline: Option<(AgentId, ProjectAuthority, u64, bool)>,
    pub(super) send_paint_clipped: Option<AgentId>,
    transfers: HashMap<AgentId, Transfer>,
    // Hold stale paints while the push/snapshot catches up to an acknowledged revision.
    observed: HashMap<AgentId, ProjectAuthority>,
    // Local correlation and a lower bound only; a receipt is not current authority.
    last_receipt: HashMap<AgentId, (String, u64)>,
    dialog: Option<Dialog>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Intent {
    ReviewTake(RequestId),
    Details,
}

#[derive(Clone)]
pub(crate) struct ReadAuthority {
    pub(crate) params: ProjectAuthorityParams,
    sequence: u64,
    intent: Intent,
    expected: Option<ProjectAuthority>,
}

#[derive(Clone)]
pub(crate) enum TransferCommand {
    TakeQuiet(TakeParams),
    TakeArchive(TakeArchiveParams),
    HandbackQuiet(HandbackQuietParams),
    HandbackLive(HandbackQuietParams),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirectScope {
    pub(super) before: ProjectAuthority,
    pub(super) name: String,
    epoch: u64,
    take_request: Option<RequestId>,
    pub(super) live_handback: bool,
}

impl DirectScope {
    pub(super) fn toggle_label(&self) -> &'static str {
        match self.before.handler {
            ProjectHandler::Director => "Take over",
            ProjectHandler::Owner => "Hand back",
        }
    }
}

struct AnswerBaseline {
    id: RequestId,
    agent: AgentId,
    authority: Option<ProjectAuthority>,
    epoch: u64,
}

struct Transfer {
    before: ProjectAuthority,
    operation_id: String,
    phase: TransferPhase,
    epoch: u64,
    live: bool,
}

impl Transfer {
    fn matches_receipt(&self, receipt: &TransferReceipt) -> bool {
        receipt.operation_id == self.operation_id
            && receipt.note_status.is_none()
            && receipt.authority.lead_id == self.before.lead_id
            && match receipt.disposition {
                TransferDisposition::Applied => {
                    receipt.authority.director_id == self.before.director_id
                        && self.before.revision.checked_add(1) == Some(receipt.authority.revision)
                        && receipt.authority.handler != self.before.handler
                }
                TransferDisposition::Refused { .. } => at_least(&receipt.authority, &self.before),
            }
    }
}

enum TransferPhase {
    Submitted,
    Check(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TransferExitState {
    Queued,
    Submitted,
    Unconfirmed,
}

struct Review {
    epoch: u64,
    before: ProjectAuthority,
    request: Option<RequestId>,
    open_count: usize,
    archive: Option<ArchiveScope>,
}

struct ArchiveScope {
    notice_ids: Vec<String>,
    requests: Vec<RequestId>,
}

struct Dialog {
    lead: AgentId,
    sequence: u64,
    screen: Screen,
    scroll: u16,
    text_area: Rect,
    viewed_rows: usize,
    // An Enter before the scope and action affordance have been drawn cannot commit.
    painted: bool,
}

enum Screen {
    Loading,
    Review(Review),
    ArchiveOffer {
        receipt: Option<TransferReceipt>,
        message: String,
        review: Review,
    },
    Progress {
        from_review: bool,
    },
    Evidence {
        receipt: Option<TransferReceipt>,
        message: String,
    },
}

const TRANSFER_ORIGIN: &str = "project transfer";

impl App {
    // Use verified ancestry to identify a *possible* project even when a row
    // lacks authority. Missing authority can block, but cannot grant a write.
    fn direct_lineage(&self, id: &AgentId) -> Option<(&AgentId, &AgentId)> {
        let forest = row_forest(&self.agents);
        let mut previous = None;
        for registration in forest.lineage(id) {
            let row = &self.agents[registration.unique()?];
            if row.parent_id.is_none() && row.role == Role::Director {
                return previous.map(|lead| (lead, &row.id));
            }
            previous = Some(&row.id);
        }
        None
    }

    pub(super) fn project_authority_for(&self, id: &AgentId) -> Option<ProjectAuthority> {
        let (lead, director) = self.direct_lineage(id)?;
        let row = self.agents.iter().find(|row| &row.id == id)?;
        let authority = row.project_authority.as_ref()?;
        if &authority.lead_id != lead || &authority.director_id != director {
            return None;
        }
        Some(authority.clone())
    }

    fn direct_project_target(&self) -> Option<AgentId> {
        let id = self.desk_project_target()?;
        self.direct_lineage(&id).map(|(lead, _)| lead.clone())
    }

    pub(super) fn direct_ready_authority(&self, id: &AgentId) -> Option<ProjectAuthority> {
        let authority = self.direct_wire_authority(id)?;
        (!self.direct.transfers.contains_key(&authority.lead_id)).then_some(authority)
    }

    fn direct_wire_authority(&self, id: &AgentId) -> Option<ProjectAuthority> {
        if !self.direct.supported || !self.direct.fresh || !self.link.connected {
            return None;
        }
        let authority = self.project_authority_for(id)?;
        // A descendant and the lead must agree. A transfer receipt may be
        // ahead of both rows, or new ancestry may invalidate older evidence.
        if self.project_authority_for(&authority.lead_id).as_ref() != Some(&authority) {
            return None;
        }
        self.direct_at_least_observed(&authority)
            .then_some(authority)
    }

    fn direct_at_least_observed(&self, authority: &ProjectAuthority) -> bool {
        self.direct
            .observed
            .get(&authority.lead_id)
            .is_none_or(|old| at_least(authority, old))
            && self
                .direct
                .last_receipt
                .get(&authority.lead_id)
                .is_none_or(|(_, revision)| authority.revision >= *revision)
    }

    fn pending_project_request(&self, lead: &AgentId) -> Option<RequestId> {
        self.inbox.requests.iter().find_map(|request| {
            self.direct_lineage(&request.agent_id)
                .is_some_and(|(member_lead, _)| member_lead == lead)
                .then(|| request.id.clone())
        })
    }

    pub(super) fn direct_handler_label(&self, id: &AgentId) -> Option<&'static str> {
        if !self.direct.supported {
            return None;
        }
        let (lead, _) = self.direct_lineage(id)?;
        if let Some(transfer) = self.direct.transfers.get(lead) {
            return Some(match transfer.phase {
                TransferPhase::Submitted if self.link.connected => "Switching…",
                _ => "Check transfer",
            });
        }
        Some(match self.direct_ready_authority(id).map(|a| a.handler) {
            Some(ProjectHandler::Owner) => "You handling",
            Some(ProjectHandler::Director) => "Director handling",
            None => "Check handler",
        })
    }

    pub(super) fn direct_composer_hint(&self) -> Option<&'static str> {
        self.direct_send_block(self.selected.as_ref()?)
    }

    fn direct_requires_fence(&self, id: &AgentId) -> bool {
        self.direct.supported
            && (self.direct_lineage(id).is_some()
                || self
                    .agents
                    .iter()
                    .any(|a| &a.id == id && a.project_authority.is_some()))
    }

    fn direct_send_block(&self, id: &AgentId) -> Option<&'static str> {
        if !self.direct_requires_fence(id) {
            return None;
        }
        let Some(authority) = self.direct_ready_authority(id) else {
            return Some(
                if self
                    .direct_lineage(id)
                    .is_some_and(|(lead, _)| self.direct.transfers.contains_key(lead))
                {
                    "Space p c check transfer; draft kept"
                } else {
                    "Space p c check handler; draft kept"
                },
            );
        };
        match authority.handler {
            ProjectHandler::Director if self.direct.live_supported => self
                .inbox
                .requests
                .iter()
                .any(|r| &r.agent_id == id)
                .then_some("Request pending · Enter in chat"),
            ProjectHandler::Director if self.direct.quiet_take_supported => {
                Some("Send unavailable · Space p h Take over")
            }
            ProjectHandler::Director => {
                Some("Send unavailable · Take over needs an up-to-date daemon")
            }
            ProjectHandler::Owner if self.pending_project_request(&authority.lead_id).is_some() => {
                Some("Request pending · Enter in chat")
            }
            ProjectHandler::Owner => None,
        }
    }

    pub(super) fn direct_current_send_authority(
        &self,
        id: &AgentId,
    ) -> Result<Option<ProjectAuthority>, &'static str> {
        if let Some(reason) = self.direct_send_block(id) {
            return Err(reason);
        }
        Ok(self.direct_ready_authority(id))
    }

    pub(super) fn direct_send_admission(
        &self,
        id: &AgentId,
    ) -> Result<Option<AuthorityFence>, &'static str> {
        let current = self.direct_current_send_authority(id)?;
        if let Some(current) = &current
            && !self
                .direct
                .send_baseline
                .as_ref()
                .is_some_and(|(at, painted, epoch, live)| {
                    at == id
                        && painted == current
                        && *epoch == self.direct.epoch
                        && *live == self.direct.live_supported
                })
        {
            return Err(if self.direct.send_paint_clipped.as_ref() == Some(id) {
                "Enlarge terminal to show Send audience; draft kept"
            } else {
                "Review the current handler before sending; draft kept"
            });
        }
        Ok(current.as_ref().map(fence))
    }

    pub(super) fn direct_send_fence(&mut self, id: &AgentId) -> Option<Option<AuthorityFence>> {
        match self.direct_send_admission(id) {
            Ok(fence) => Some(fence),
            Err(reason) => {
                self.notice(Severity::Warning, reason);
                None
            }
        }
    }

    pub(super) fn direct_clear_composer_paint(&mut self) {
        self.direct.send_baseline = None;
        self.direct.send_paint_clipped = None;
    }

    pub(super) fn direct_paint_composer(&mut self, id: &AgentId) {
        if self.input_owner() != InputOwner::Pane || self.selected.as_ref() != Some(id) {
            return;
        }
        self.direct.send_baseline = self
            .direct_ready_authority(id)
            .map(|a| (id.clone(), a, self.direct.epoch, self.direct.live_supported));
    }

    pub(super) fn direct_shared_reply(&self, id: &AgentId) -> bool {
        self.direct.live_supported
            && self
                .direct_ready_authority(id)
                .is_some_and(|a| a.handler == ProjectHandler::Director)
    }

    pub(super) fn direct_valid_send_fence(&self, submission: &Submission) -> bool {
        self.direct_current_send_authority(&submission.id)
            .is_ok_and(|current| current.as_ref().map(fence) == submission.authority)
    }

    pub(super) fn direct_transfer_dispatchable(&self, lead: &AgentId, operation_id: &str) -> bool {
        self.direct.transfers.get(lead).is_some_and(|op| {
            op.operation_id == operation_id
                && op.epoch == self.direct.epoch
                && self.guarded_connection_ready()
                && (if op.live {
                    self.direct.live_supported
                } else {
                    self.toggle_supported(op.before.handler)
                        && (op.before.handler != ProjectHandler::Owner
                            || !self.direct.live_supported)
                })
                && self.direct_wire_authority(lead).as_ref() == Some(&op.before)
        })
    }

    pub(super) fn direct_reset_form(&mut self) {
        self.direct.answer_baseline = None;
    }

    pub(super) fn direct_paint_form(&mut self) {
        if self.input_owner() != InputOwner::Pane || !self.inbox.detail_open {
            return;
        }
        let Some(request) = self.inbox_actionable_request() else {
            return;
        };
        if self
            .direct
            .answer_baseline
            .as_ref()
            .is_some_and(|b| b.id == request.id && b.agent == request.agent_id)
        {
            return;
        }
        self.direct.answer_baseline = Some(AnswerBaseline {
            id: request.id.clone(),
            agent: request.agent_id.clone(),
            authority: self.direct_ready_authority(&request.agent_id),
            epoch: self.direct.epoch,
        });
    }

    pub(super) fn direct_answer_fence(
        &mut self,
        id: &AgentId,
        request: &RequestId,
    ) -> Option<Option<AuthorityFence>> {
        if !self.direct_requires_fence(id) {
            return Some(None);
        }
        if !self
            .inbox
            .requests
            .iter()
            .any(|r| &r.id == request && &r.agent_id == id)
        {
            self.inbox_issue(
                request,
                "That exact request is no longer open; nothing sent",
            );
            return None;
        }
        if let Some(authority) = self.direct_ready_authority(id)
            && self
                .direct
                .answer_baseline
                .as_ref()
                .is_some_and(|baseline| {
                    &baseline.id == request
                        && &baseline.agent == id
                        && baseline.authority.as_ref() == Some(&authority)
                        && baseline.epoch == self.direct.epoch
                })
        {
            return Some(Some(fence(&authority)));
        }
        self.inbox_issue(
            request,
            "Reopen this request with current project authority before answering; nothing sent",
        );
        None
    }

    pub(super) fn direct_leader_scope(&self) -> Option<(String, String)> {
        let lead = self.direct_project_target()?;
        let scope = self.direct_ready_authority(&lead);
        let handler = self.direct_handler_label(&lead)?;
        let token = match scope {
            Some(a) => format!("{}:{}:{}:{handler}", lead.0, a.director_id.0, a.revision),
            None => {
                let (_, director) = self.direct_lineage(&lead)?;
                format!("{}:{}:{handler}", lead.0, director.0)
            }
        };
        Some((token, format!("{} · {handler}", self.agent_name(&lead))))
    }

    #[cfg(test)]
    pub(super) fn can_work_directly(&self) -> bool {
        self.direct_project_target()
            .and_then(|id| self.direct_ready_authority(&id))
            .is_some_and(|a| a.handler == ProjectHandler::Director)
    }

    #[cfg(test)]
    pub(super) fn can_hand_back(&self) -> bool {
        self.direct_project_target()
            .and_then(|id| self.direct_ready_authority(&id))
            .is_some_and(|a| a.handler == ProjectHandler::Owner)
    }

    pub(super) fn direct_scope_for(&self, id: &AgentId) -> Option<DirectScope> {
        let before = self.direct_ready_authority(id)?;
        let name = safe_inline(&self.agent_name(&before.lead_id));
        let take_request = if before.handler == ProjectHandler::Director {
            self.pending_project_request(&before.lead_id)
        } else {
            None
        };
        Some(DirectScope {
            live_handback: before.handler == ProjectHandler::Owner && self.direct.live_supported,
            before,
            name,
            epoch: self.direct.epoch,
            take_request,
        })
    }

    pub(super) fn project_direct_scope(&self) -> Option<DirectScope> {
        let lead = self.direct_project_target()?;
        if self.has_addressed_chat()
            && !self.has_explicit_project_scope()
            && self.topic_id().is_none()
        {
            let scope = self.direct_scope_for(self.selected.as_ref()?)?;
            (scope.before.lead_id == lead).then_some(scope)
        } else {
            self.direct_scope_for(&lead)
        }
    }

    pub(super) fn toggle_supported(&self, handler: ProjectHandler) -> bool {
        match handler {
            ProjectHandler::Director => self.direct.quiet_take_supported,
            ProjectHandler::Owner => self.direct.live_supported || self.direct.quiet_supported,
        }
    }

    fn guarded_connection_ready(&self) -> bool {
        self.link.connected
            && !self.link.snapshot_inflight
            && (!self.authoritative_snapshot_received || self.link.state == super::Link::Up)
    }

    pub(super) fn begin_project_toggle(&mut self, scope: DirectScope) {
        let lead = scope.before.lead_id.clone();
        let handler = scope.before.handler;
        let project = &scope.name;
        if !self.toggle_supported(handler) {
            self.notice(
                Severity::Warning,
                format!(
                    "{project}: {} is unavailable on this daemon.",
                    scope.toggle_label()
                ),
            );
            return;
        }
        let blocked = if !self.command_worker_open() || !self.guarded_connection_ready() {
            Some("Wait for the connection, then open the command again.")
        } else if self.direct_scope_for(&lead).as_ref() != Some(&scope) {
            Some("Project handler or request changed; open the command again.")
        } else if handler == ProjectHandler::Owner
            && !scope.live_handback
            && self.pending_project_request(&lead).is_some()
        {
            Some("Open Inbox and resolve the pending request first.")
        } else {
            None
        };
        if let Some(reason) = blocked {
            self.notice(Severity::Warning, format!("{project}: {reason}"));
            return;
        }
        if let Some(request) = scope.take_request {
            self.dismiss_pickers();
            self.direct_query(lead, Intent::ReviewTake(request));
            return;
        }
        let operation_id = match operation_id::new_id() {
            Ok(id) => id,
            Err(error) => {
                self.notice(
                    Severity::Error,
                    format!("{project}: transfer not attempted: {error}"),
                );
                return;
            }
        };
        let command = match handler {
            ProjectHandler::Director => TransferCommand::TakeQuiet(TakeParams {
                lead_id: lead.clone(),
                director_id: scope.before.director_id.clone(),
                expected_revision: scope.before.revision,
                operation_id: operation_id.clone(),
                expected_open_request_id: None,
            }),
            ProjectHandler::Owner => {
                let params = HandbackQuietParams {
                    lead_id: lead.clone(),
                    director_id: scope.before.director_id.clone(),
                    expected_revision: scope.before.revision,
                    operation_id: operation_id.clone(),
                };
                if scope.live_handback {
                    TransferCommand::HandbackLive(params)
                } else {
                    TransferCommand::HandbackQuiet(params)
                }
            }
        };
        if self.queue(Work::ProjectTransfer {
            lead: lead.clone(),
            operation_id: operation_id.clone(),
            command,
        }) {
            self.direct.transfers.insert(
                lead,
                Transfer {
                    before: scope.before,
                    operation_id,
                    phase: TransferPhase::Submitted,
                    epoch: scope.epoch,
                    live: scope.live_handback,
                },
            );
        }
    }

    pub(super) fn direct_status_command(&self) -> Option<&'static str> {
        let lead = self.direct_project_target()?;
        self.direct.supported.then(|| {
            if self.direct.transfers.contains_key(&lead) {
                "Check transfer"
            } else if self.direct_ready_authority(&lead).is_none() {
                "Check handler"
            } else {
                "Handler status"
            }
        })
    }

    pub(super) fn open_direct_details(&mut self) {
        if !self.direct.supported {
            self.notice(
                Severity::Warning,
                "Project status is unavailable on this connection.",
            );
            return;
        }
        if let Some(lead) = self.direct_project_target() {
            self.clear_leader();
            self.dismiss_pickers();
            self.direct_query(lead, Intent::Details);
        }
    }

    pub(super) fn exit_project_transfers(&self) -> Vec<(AgentId, String, TransferExitState)> {
        let mut transfers: Vec<_> = self
            .direct
            .transfers
            .iter()
            .map(|(lead, op)| {
                let state = match &op.phase {
                    TransferPhase::Check(_) => TransferExitState::Unconfirmed,
                    TransferPhase::Submitted
                        if matches!(&self.pending,
                    Some(Work::ProjectTransfer { lead: queued, operation_id, .. })
                    if queued == lead && operation_id == &op.operation_id) =>
                    {
                        TransferExitState::Queued
                    }
                    TransferPhase::Submitted => TransferExitState::Submitted,
                };
                (lead.clone(), op.operation_id.clone(), state)
            })
            .collect();
        transfers.sort_by(|(a, ..), (b, ..)| a.0.cmp(&b.0));
        transfers
    }

    fn direct_query(&mut self, lead: AgentId, intent: Intent) {
        self.direct.sequence += 1;
        self.direct.due = None;
        let sequence = self.direct.sequence;
        let transfer = self.direct.transfers.get(&lead);
        let expected = self.direct_ready_authority(&lead);
        let screen = if transfer.is_some_and(|op| matches!(op.phase, TransferPhase::Submitted)) {
            Screen::Progress { from_review: false }
        } else if !self.link.connected || !self.command_worker_open() {
            Screen::Evidence {
                receipt: None,
                message: if transfer.is_some() {
                    "Offline. The earlier operation may have applied. No retry attempted."
                } else {
                    "Offline. This status check made no changes."
                }
                .into(),
            }
        } else {
            let intent = if transfer.is_some() || expected.is_none() {
                Intent::Details
            } else {
                intent
            };
            self.direct.due = Some(ReadAuthority {
                params: ProjectAuthorityParams {
                    lead_id: lead.clone(),
                    operation_id: transfer.map(|op| op.operation_id.clone()).or_else(|| {
                        if intent == Intent::Details {
                            self.direct
                                .last_receipt
                                .get(&lead)
                                .map(|(id, _)| id.clone())
                        } else {
                            None
                        }
                    }),
                },
                sequence,
                intent,
                expected,
            });
            Screen::Loading
        };
        self.direct.dialog = Some(Dialog {
            lead,
            sequence,
            screen,
            scroll: 0,
            text_area: Rect::default(),
            viewed_rows: 0,
            painted: false,
        });
        self.dirty = true;
    }

    pub(super) fn direct_has_dialog(&self) -> bool {
        self.direct.dialog.is_some()
    }

    pub(super) fn take_direct_read(&mut self) -> Option<Work> {
        self.direct.due.take().map(Work::ProjectAuthority)
    }

    pub(super) fn direct_snapshot(&mut self, supported: bool) {
        // A mismatched/older server after reconnect must not make a previously
        // enforced branch writable without a fresh authority fence.
        self.direct.supported |= supported;
        self.direct.fresh = supported && self.link.connected;
    }

    pub(super) fn direct_disconnected(&mut self) {
        self.direct.fresh = false;
        self.direct.quiet_supported = false;
        self.direct.quiet_take_supported = false;
        self.direct.live_supported = false;
        self.direct.epoch = self.direct.epoch.wrapping_add(1);
        self.direct.due = None;
        if let Some(dialog) = &mut self.direct.dialog {
            dialog.painted = false;
            if matches!(dialog.screen, Screen::Loading) {
                dialog.screen = Screen::Evidence {
                    receipt: None,
                    message: "Connection lost. Check status after reconnecting.".into(),
                };
            }
        }
        self.dirty = true;
    }

    pub(super) fn direct_read_completed(
        &mut self,
        request: ReadAuthority,
        result: Result<ProjectAuthorityResult, String>,
    ) {
        let lead = &request.params.lead_id;
        let visible = self.direct.dialog.as_ref().is_some_and(|d| {
            d.sequence == request.sequence && &d.lead == lead && matches!(d.screen, Screen::Loading)
        });
        let reconciles = request.params.operation_id.as_ref().is_some_and(|id| {
            self.direct.transfers.get(lead).is_some_and(|op| {
                &op.operation_id == id && matches!(op.phase, TransferPhase::Check(_))
            })
        });
        if !visible && !reconciles {
            return;
        }
        let data = match result {
            Ok(data) => data,
            Err(error) => {
                if visible {
                    self.direct_screen(
                        lead,
                        Screen::Evidence {
                            receipt: None,
                            message: format!("Status unavailable: {error}"),
                        },
                    );
                }
                return;
            }
        };
        // Current authority and the recorded outcome are independent evidence.
        // Only the current field of a read may update the authority observation.
        let authority = data.authority.filter(|a| &a.lead_id == lead);
        let still_current =
            authority.is_some() && self.direct_ready_authority(lead).as_ref() == authority.as_ref();
        let observed = authority.as_ref().is_some_and(|a| self.direct_observe(a));
        self.link.lists_due |= self.link.connected && !still_current;
        let receipt = data.receipt.filter(|receipt| {
            &receipt.authority.lead_id == lead
                && request
                    .params
                    .operation_id
                    .as_ref()
                    .is_none_or(|id| &receipt.operation_id == id)
                && (!reconciles || self.direct.transfers[lead].matches_receipt(receipt))
        });
        if reconciles && let Some(receipt) = &receipt {
            self.remember_direct_receipt(receipt);
            self.dirty = true;
        }
        if !visible {
            return;
        }
        let Intent::ReviewTake(expected_request) = request.intent else {
            let current = authority.filter(|a| observed && self.direct_at_least_observed(a));
            let mut message = if let Some(a) = &current {
                format!(
                    "Current on read: {} · revision {}.\nDirector ID: {}",
                    handler_name(a.handler),
                    a.revision,
                    safe_inline(&a.director_id.0)
                )
            } else {
                "Current handler not verified on this read.".into()
            };
            if receipt.is_none() && request.params.operation_id.is_some() {
                message.push_str(
                    "\nOutcome unknown; not retried.\nNo matching receipt for this operation.",
                );
            } else {
                message.push_str("\nA read never repeats a transfer.");
            }
            if current.is_some() && !data.protected_members.is_empty() {
                for id in &data.protected_members {
                    message.push_str("\nStill finishing privately: ");
                    message.push_str(&safe_inline(&id.0));
                }
                message.push_str("\nSend separately after it settles, or take over.");
            }
            let review = current
                .filter(|a| {
                    still_current
                        && Some(a) == request.expected.as_ref()
                        && self.direct.live_supported
                        && a.handler == ProjectHandler::Director
                        && !data.queued_notice_ids.is_empty()
                })
                .map(|before| {
                    let mut requests = data.pending_requests;
                    requests.sort_by(|a, b| a.0.cmp(&b.0));
                    Review {
                        epoch: self.direct.epoch,
                        before,
                        request: requests.first().cloned(),
                        open_count: requests.len(),
                        archive: Some(ArchiveScope {
                            notice_ids: data.queued_notice_ids,
                            requests,
                        }),
                    }
                });
            let screen = if let Some(review) = review.filter(|r| self.review_take_current(r)) {
                message.push_str("\nQueued replies are eligible for archive before Take over.");
                Screen::ArchiveOffer {
                    receipt,
                    message,
                    review,
                }
            } else {
                Screen::Evidence { receipt, message }
            };
            self.direct_screen(lead, screen);
            return;
        };
        let Some(authority) = authority else {
            self.direct_screen(
                lead,
                Screen::Evidence {
                    receipt: None,
                    message: "Project authority not verified.".into(),
                },
            );
            return;
        };
        if !still_current
            || request.expected.as_ref() != Some(&authority)
            || authority.handler != ProjectHandler::Director
            || !data.pending_requests.contains(&expected_request)
        {
            self.link.lists_due = true;
            self.direct_screen(lead, Screen::Evidence { receipt, message: "Project handler or request changed. Nothing submitted; reopen the Project command.".into() });
            return;
        }
        self.direct_screen(
            lead,
            Screen::Review(Review {
                epoch: self.direct.epoch,
                before: authority,
                request: Some(expected_request),
                open_count: data.pending_requests.len(),
                archive: None,
            }),
        );
    }

    // Revisions are monotone for the lead, including across director replacement.
    fn direct_observe(&mut self, authority: &ProjectAuthority) -> bool {
        if !self.direct_at_least_observed(authority)
            || self
                .project_authority_for(&authority.lead_id)
                .is_some_and(|row| !at_least(authority, &row))
        {
            return false;
        }
        self.direct
            .observed
            .insert(authority.lead_id.clone(), authority.clone());
        true
    }

    fn remember_direct_receipt(&mut self, receipt: &TransferReceipt) {
        let lead = &receipt.authority.lead_id;
        self.direct
            .transfers
            .remove(lead)
            .expect("matching transfer");
        self.direct.last_receipt.insert(
            lead.clone(),
            (receipt.operation_id.clone(), receipt.authority.revision),
        );
    }

    fn direct_screen(&mut self, lead: &AgentId, screen: Screen) -> bool {
        let Some(dialog) = self.direct.dialog.as_mut().filter(|d| &d.lead == lead) else {
            return false;
        };
        dialog.screen = screen;
        dialog.scroll = 0;
        dialog.viewed_rows = 0;
        dialog.painted = false;
        self.dirty = true;
        true
    }

    fn review_take_current(&self, review: &Review) -> bool {
        if review.epoch != self.direct.epoch
            || self.direct_ready_authority(&review.before.lead_id).as_ref() != Some(&review.before)
            || !self.guarded_connection_ready()
        {
            return false;
        }
        let requests = self.inbox.requests.iter().filter(|r| {
            self.direct_lineage(&r.agent_id)
                .is_some_and(|(lead, _)| lead == &review.before.lead_id)
        });
        if let Some(archive) = &review.archive {
            let mut current: Vec<_> = requests.map(|r| r.id.clone()).collect();
            current.sort_by(|a, b| a.0.cmp(&b.0));
            self.direct.live_supported && current == archive.requests
        } else {
            self.direct.quiet_take_supported
                && requests
                    .into_iter()
                    .any(|r| Some(&r.id) == review.request.as_ref())
        }
    }

    fn begin_direct_transfer(&mut self, review: Review) {
        let lead = review.before.lead_id.clone();
        if !self.review_take_current(&review) {
            self.direct_screen(
                &lead,
                Screen::Evidence {
                    receipt: None,
                    message: "Authority changed. Nothing submitted. Reopen the Project command."
                        .into(),
                },
            );
            return;
        }
        let operation_id = match operation_id::new_id() {
            Ok(id) => id,
            Err(error) => {
                self.notice(Severity::Error, format!("Transfer not attempted: {error}"));
                self.direct_screen(&lead, Screen::Review(review));
                return;
            }
        };
        let take = TakeParams {
            lead_id: lead.clone(),
            director_id: review.before.director_id.clone(),
            expected_revision: review.before.revision,
            operation_id: operation_id.clone(),
            expected_open_request_id: review.request.clone(),
        };
        let command = if let Some(archive) = &review.archive {
            TransferCommand::TakeArchive(TakeArchiveParams {
                take,
                expected_notice_ids: archive.notice_ids.clone(),
                expected_request_ids: archive.requests.clone(),
            })
        } else {
            TransferCommand::TakeQuiet(take)
        };
        if !self.queue(Work::ProjectTransfer {
            lead: lead.clone(),
            operation_id: operation_id.clone(),
            command,
        }) {
            // Keep the exact reviewed scope until a new explicit Enter.
            self.direct_screen(&lead, Screen::Review(review));
            return;
        }
        self.direct.transfers.insert(
            lead.clone(),
            Transfer {
                before: review.before,
                operation_id,
                phase: TransferPhase::Submitted,
                epoch: review.epoch,
                live: review.archive.is_some(),
            },
        );
        self.direct_screen(&lead, Screen::Progress { from_review: true });
    }

    pub(super) fn direct_transfer_completed(
        &mut self,
        lead: AgentId,
        operation_id: String,
        result: OperationResult<TransferReceipt>,
    ) {
        let Some(transfer) = self
            .direct
            .transfers
            .get(&lead)
            .filter(|op| op.operation_id == operation_id)
        else {
            return;
        };
        let live_handback = transfer.live && transfer.before.handler == ProjectHandler::Owner;
        let dialog = self.direct.dialog.as_ref().filter(|d| d.lead == lead);
        let for_operation = dialog
            .is_some_and(|d| matches!(d.screen, Screen::Progress { .. } | Screen::Evidence { .. }));
        let in_review = dialog
            .is_some_and(|d| matches!(d.screen, Screen::Progress { from_review: true }))
            && self.input_owner() == InputOwner::Direct;
        self.link.lists_due |= self.link.connected;
        let screen = match result {
            Ok(receipt) if transfer.matches_receipt(&receipt) => {
                let observed = self.direct_observe(&receipt.authority);
                self.remember_direct_receipt(&receipt);
                match &receipt.disposition {
                    TransferDisposition::Applied
                        if !observed || !self.direct_receipt_in_scope(&receipt) =>
                    {
                        Screen::Evidence {
                            receipt: Some(receipt),
                            message: "Transfer applied at the recorded revision. Check the current handler separately.".into(),
                        }
                    }
                    TransferDisposition::Applied => {
                        let action = match receipt.authority.handler {
                            ProjectHandler::Director => "Handed back",
                            ProjectHandler::Owner => "Took over",
                        };
                        let mut message = transfer_confirmation(action, &self.agent_name(&lead));
                        if live_handback {
                            let detail = "Earlier work stays private.";
                            let full = format!("{message} {detail}");
                            // Keep the receipt intact at the last painted width and
                            // under the banner's 80-cell preview cap.
                            let width = usize::from(self.direct.last_painted_width).min(80);
                            if Line::raw(full.as_str()).width() <= width {
                                self.notice(Severity::Info, &full);
                            } else {
                                self.notice_detail(Severity::Info, message, detail.into());
                            }
                            message = full;
                        } else {
                            self.notice(Severity::Info, &message);
                        }
                        if in_review {
                            self.direct.dialog = None;
                        }
                        if in_review || !for_operation {
                            return;
                        }
                        Screen::Evidence { receipt: Some(receipt), message }
                    }
                    TransferDisposition::Refused { reason } => Screen::Evidence {
                        receipt: Some(receipt.clone()),
                        message: format!("{}: {reason}", self.agent_name(&lead)),
                    },
                }
            }
            Err(OperationError::NotAttempted(reason)) | Err(OperationError::Refused(reason)) => {
                self.direct.transfers.remove(&lead);
                Screen::Evidence {
                    receipt: None,
                    message: format!("{}: {reason}", self.agent_name(&lead)),
                }
            }
            other => {
                let reason = match other {
                    Err(OperationError::Unconfirmed(reason)) => reason,
                    _ => {
                        "Receipt did not match the operation, project, revision and handler".into()
                    }
                };
                let phase = &mut self
                    .direct
                    .transfers
                    .get_mut(&lead)
                    .expect("matching transfer")
                    .phase;
                let first_check = matches!(phase, TransferPhase::Submitted);
                *phase = TransferPhase::Check(reason.clone());
                if first_check {
                    self.recovery(
                    RecoveryOrigin::Mutation(TRANSFER_ORIGIN, lead.clone()), Severity::Error,
                    format!("Check transfer for {}", self.agent_name(&lead)),
                    format!("Operation {operation_id} unconfirmed: {reason}. Open Project → Check transfer (Space p c) for this lead. A status check never retries the transfer."),
                );
                }
                if !for_operation {
                    return;
                }
                Screen::Evidence {
                    receipt: None,
                    message: "Outcome unknown. Check this operation; do not repeat it.".into(),
                }
            }
        };
        if for_operation {
            self.direct_screen(&lead, screen);
        } else if let Screen::Evidence { message, .. } = screen {
            self.notice(Severity::Warning, message);
        }
        self.dirty = true;
    }

    fn direct_receipt_in_scope(&self, receipt: &TransferReceipt) -> bool {
        let a = &receipt.authority;
        self.link.connected
            && self.direct.fresh
            && self
                .direct_lineage(&a.lead_id)
                .is_some_and(|(lead, director)| lead == &a.lead_id && director == &a.director_id)
            && self.direct_at_least_observed(a)
            && self
                .project_authority_for(&a.lead_id)
                .is_none_or(|row| at_least(a, &row))
    }

    pub(super) fn handle_direct_context_key(&mut self, key: KeyEvent) -> bool {
        if self.focus != Focus::Transcript
            || key.code != KeyCode::Enter
            || key.kind != KeyEventKind::Press
            || !key.modifiers.is_empty()
        {
            return false;
        }
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let Some((lead, _)) = self.direct_lineage(&id) else {
            return false;
        };
        if self.direct.transfers.contains_key(lead) {
            self.direct_query(lead.clone(), Intent::Details);
            return true;
        }
        let Some(authority) = self.direct_ready_authority(&id) else {
            return false;
        };
        let request = if authority.handler == ProjectHandler::Owner {
            self.pending_project_request(&authority.lead_id)
        } else {
            self.inbox
                .requests
                .iter()
                .find(|r| r.agent_id == id)
                .map(|r| r.id.clone())
        };
        if let Some(request) = request.filter(|_| self.transcript.view.focused.is_none()) {
            self.open_exact_direct_request(&request);
            return true;
        }
        false
    }

    fn open_exact_direct_request(&mut self, request: &RequestId) {
        if self.inbox.requests.iter().any(|r| &r.id == request) {
            self.dismiss_project_desk();
        }
        if self.open_request_by_id(request) {
            self.direct_reset_form();
            self.direct.dialog = None;
        } else {
            self.notice(
                Severity::Warning,
                "That request is no longer open; no answer submitted",
            );
        }
    }

    pub(super) fn handle_direct_key(&mut self, key: KeyEvent) -> bool {
        let Some(dialog) = self.direct.dialog.as_mut() else {
            return false;
        };
        self.dirty = true;
        let lead = dialog.lead.clone();
        let press = key.kind == KeyEventKind::Press;
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Esc if press => {
                self.direct.dialog = None;
                self.direct.due = None;
            }
            KeyCode::Up | KeyCode::Char('k') if plain => {
                dialog.scroll = dialog.scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') if plain => {
                dialog.scroll = dialog.scroll.saturating_add(1)
            }
            KeyCode::PageUp if plain => dialog.scroll = dialog.scroll.saturating_sub(6),
            KeyCode::PageDown if plain => dialog.scroll = dialog.scroll.saturating_add(6),
            KeyCode::Char('a')
                if press
                    && plain
                    && dialog.painted
                    && matches!(dialog.screen, Screen::ArchiveOffer { .. }) =>
            {
                let Screen::ArchiveOffer { review, .. } =
                    std::mem::replace(&mut dialog.screen, Screen::Loading)
                else {
                    unreachable!();
                };
                self.direct_screen(&lead, Screen::Review(review));
            }
            KeyCode::Enter if press && plain && dialog.painted => match &dialog.screen {
                Screen::Review(_) => {
                    let Screen::Review(review) =
                        std::mem::replace(&mut dialog.screen, Screen::Loading)
                    else {
                        unreachable!();
                    };
                    self.begin_direct_transfer(review);
                }
                Screen::Evidence { .. } => self.direct_query(lead, Intent::Details),
                _ => {}
            },
            _ => {}
        }
        true
    }

    pub(super) fn invalidate_direct_paint(&mut self) {
        if let Some(dialog) = &mut self.direct.dialog {
            dialog.painted = false;
            dialog.viewed_rows = 0;
            dialog.text_area = Rect::default();
        }
    }

    pub(super) fn direct_mouse(&mut self, kind: MouseEventKind, at: Position) {
        let Some(dialog) = self.direct.dialog.as_mut() else {
            return;
        };
        if dialog.text_area.contains(at) {
            match kind {
                MouseEventKind::ScrollUp => dialog.scroll = dialog.scroll.saturating_sub(3),
                MouseEventKind::ScrollDown => dialog.scroll = dialog.scroll.saturating_add(3),
                _ => return,
            }
            self.dirty = true;
        }
    }

    pub(super) fn draw_direct(&mut self, frame: &mut Frame<'_>, available: Rect) {
        self.direct.last_painted_width = available.width;
        if self.input_owner() != InputOwner::Direct || available.width < 8 || available.height < 5 {
            if let Some(dialog) = &mut self.direct.dialog {
                dialog.painted = false;
            }
            return;
        }
        let Some(dialog) = self.direct.dialog.as_ref() else {
            return;
        };
        let lead = self.agent_label(
            &dialog.lead,
            usize::from(available.width.saturating_sub(22)),
        );
        let transfer = self.direct.transfers.get(&dialog.lead);
        let review = match &dialog.screen {
            Screen::Review(review) => Some(review),
            _ => None,
        };
        let stale_review = review.is_some_and(|review| !self.review_take_current(review))
            || matches!(&dialog.screen, Screen::ArchiveOffer { review, .. }
                if !self.review_take_current(review));
        let (heading, text, mut hint) = dialog_copy(&dialog.screen, transfer, self.link.connected);
        let inner = surface::sheet(frame, available, heading, true);
        let mut scope = vec![Line::from(vec![
            Span::styled("Project  ", theme::MUTED),
            surface::literal(&lead, theme::ACCENT.bold()),
        ])];
        scope.push(surface::field("Lead ID", &dialog.lead.0));
        if let Some(review) = review {
            let a = &review.before;
            let director =
                self.agent_label(&a.director_id, usize::from(inner.width.saturating_sub(13)));
            let route = format!("{director} → You");
            scope.push(Line::from(vec![
                Span::styled("Handler  ", theme::MUTED),
                surface::literal(&route, surface::CONSEQUENCE),
            ]));
            scope.push(surface::field("Director ID", &a.director_id.0));
            scope.push(Line::styled(
                format!("Revision {}", a.revision),
                theme::MUTED,
            ));
        }
        let scope = surface::rows(scope, inner.width);
        let scope_rows = u16::try_from(scope.len()).unwrap_or(u16::MAX);
        let [scope_area, body, hint_row] = Layout::vertical([
            Constraint::Length(scope_rows.min(inner.height.saturating_sub(2))),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(Paragraph::new(scope), scope_area);
        let lines = surface::rows(text, body.width);
        let dialog = self.direct.dialog.as_mut().expect("visible dialog");
        dialog.painted =
            scope_area.height >= scope_rows && body.height >= 1 && available.width >= 30;
        if dialog.text_area != body {
            dialog.viewed_rows = 0;
            dialog.scroll = 0;
        }
        dialog.text_area = body;
        let max_scroll = lines.len().saturating_sub(body.height.into());
        dialog.scroll = dialog
            .scroll
            .min(u16::try_from(max_scroll).unwrap_or(u16::MAX));
        let first = usize::from(dialog.scroll);
        if first <= dialog.viewed_rows {
            dialog.viewed_rows = dialog
                .viewed_rows
                .max(first.saturating_add(body.height.into()));
        }
        if matches!(dialog.screen, Screen::Review(_)) && dialog.viewed_rows < lines.len() {
            hint = direct_hint("Scroll to review", "Esc", "cancel");
            dialog.painted = false;
        }
        frame.render_widget(Paragraph::new(lines).scroll((dialog.scroll, 0)), body);
        if stale_review {
            hint = direct_hint("Scope changed", "Esc", "close");
            dialog.painted = false;
        } else if (!dialog.painted || hint.width() > usize::from(hint_row.width))
            && hint
                .spans
                .first()
                .is_some_and(|span| span.content == "Enter" || span.content == "a")
        {
            hint = direct_hint("Resize to continue", "Esc", "close");
            dialog.painted = false;
        }
        surface::draw_row(frame, hint_row, hint);
    }
}

fn at_least(current: &ProjectAuthority, previous: &ProjectAuthority) -> bool {
    current.revision > previous.revision || current == previous
}

fn fence(a: &ProjectAuthority) -> AuthorityFence {
    AuthorityFence {
        lead_id: a.lead_id.clone(),
        revision: a.revision,
    }
}

fn transfer_confirmation(action: &str, name: &str) -> String {
    let name = safe_inline(name);
    let stop = if name.ends_with(['.', '?', '!', '…']) {
        ""
    } else {
        "."
    };
    format!("{action} {name}{stop}")
}

fn handler_name(handler: ProjectHandler) -> &'static str {
    match handler {
        ProjectHandler::Director => "Director",
        ProjectHandler::Owner => "You",
    }
}

fn earlier_delivery(status: ReturnNoteStatus) -> &'static str {
    match status {
        ReturnNoteStatus::Queued => "Earlier delivery: awaiting acknowledgement.",
        ReturnNoteStatus::Acknowledged => "Earlier delivery: acknowledged.",
        ReturnNoteStatus::Unconfirmed => "Earlier delivery: unconfirmed.",
        ReturnNoteStatus::Archived => "Earlier delivery: archived, not sent.",
    }
}

fn dialog_copy(
    screen: &Screen,
    transfer: Option<&Transfer>,
    connected: bool,
) -> (Line<'static>, Vec<Line<'static>>, Line<'static>) {
    let operation = || {
        let mut rows = Vec::new();
        if let Some(op) = transfer {
            rows.push(surface::field("Operation", &op.operation_id));
            rows.push(surface::field(
                "Last confirmed",
                &format!(
                    "{} · rev {}",
                    handler_name(op.before.handler),
                    op.before.revision
                ),
            ));
        }
        rows
    };
    let esc = |verb| surface::action("Esc", verb, theme::MUTED);
    let review_actions = |verb, back| {
        surface::actions(&[("Enter", verb, theme::ACCENT), ("Esc", back, theme::MUTED)])
    };
    match screen {
        Screen::Loading => (
            surface::title("Check project", theme::ACCENT),
            vec![
                "Reading authority and open requests…".into(),
                Line::styled("This is a read, not a retry.", theme::MUTED),
            ],
            esc("close"),
        ),
        Screen::Review(review) => {
            let mut text = vec![
                surface::title("Your decision", theme::ACCENT),
                "Take over this lead and its branch.".into(),
                "Other projects stay with their director.".into(),
                Line::default(),
                surface::field("Open requests", &review.open_count.to_string()),
            ];
            if let Some(request) = &review.request {
                text.push(surface::field("Reviewed request", &request.0));
            }
            if let Some(archive) = &review.archive {
                for request in &archive.requests {
                    if Some(request) != review.request.as_ref() {
                        text.push(surface::field("Also open", &request.0));
                    }
                }
                text.extend([
                    surface::field("Queued replies", &archive.notice_ids.len().to_string()),
                    Line::styled(
                        "Archive queued replies instead of sending them to this director.",
                        surface::CONSEQUENCE,
                    ),
                    Line::styled(
                        "This permanently removes the queued reply text. Earlier answers still stand.",
                        surface::CONSEQUENCE,
                    ),
                ]);
            }
            text.push("No answer or prompt will be sent.".into());
            text.push(Line::styled(
                "Earlier actions may still finish.",
                surface::CONSEQUENCE,
            ));
            let (heading, action) = if review.archive.is_some() {
                ("Archive replies and take over?", "archive & take")
            } else {
                ("Take over this project?", "take over")
            };
            (
                surface::title(heading, theme::ACCENT),
                text,
                review_actions(action, "cancel"),
            )
        }
        Screen::Progress { .. } => {
            let mut text = operation();
            text.push(Line::default());
            text.push(if connected {
                "Waiting for the daemon receipt; earlier work may still finish.".into()
            } else {
                Line::styled(
                    "Connection lost before confirmation. Current handler not verified.",
                    surface::CONSEQUENCE,
                )
            });
            text.push(Line::styled(
                "Answer and send held. No automatic retry.",
                surface::CONSEQUENCE,
            ));
            (
                if connected {
                    surface::title("Switching…", theme::ACCENT)
                } else {
                    surface::title("Check transfer", theme::ACCENT)
                },
                text,
                esc("browse without changing authority"),
            )
        }
        Screen::Evidence { receipt, message }
        | Screen::ArchiveOffer {
            receipt, message, ..
        } => {
            let mut text = operation();
            text.extend(surface::body(message, surface::CONSEQUENCE));
            if let Some(receipt) = receipt {
                text.push(Line::default());
                text.extend(receipt_details(receipt));
            }
            if let Some(TransferPhase::Check(reason)) = transfer.map(|op| &op.phase) {
                text.extend(surface::body(reason, Default::default()));
            }
            (
                surface::title("Transfer details", theme::ACCENT),
                text,
                if matches!(screen, Screen::ArchiveOffer { .. }) {
                    surface::actions(&[
                        ("a", "review archive & take", theme::ACCENT),
                        ("Esc", "close", theme::MUTED),
                    ])
                } else {
                    review_actions("check status", "close")
                },
            )
        }
    }
}

fn direct_hint(status: &str, key: &str, verb: &str) -> Line<'static> {
    Line::from(
        [
            surface::literal(status, surface::CONSEQUENCE),
            Span::styled(" · ", theme::MUTED),
        ]
        .into_iter()
        .chain(surface::action(key, verb, theme::MUTED).spans)
        .collect::<Vec<_>>(),
    )
}

fn receipt_details(receipt: &TransferReceipt) -> Vec<Line<'static>> {
    let disposition = match &receipt.disposition {
        TransferDisposition::Applied => Span::styled("Applied", theme::OK.bold()),
        TransferDisposition::Refused { reason } => {
            surface::literal(&format!("Refused: {reason}"), theme::ERROR.bold())
        }
    };
    let mut lines = vec![
        surface::field("Recorded operation", &receipt.operation_id),
        Line::from(vec![
            disposition,
            Span::styled(
                format!(
                    " · {} · rev {}",
                    handler_name(receipt.authority.handler),
                    receipt.authority.revision
                ),
                theme::MUTED,
            ),
        ]),
        surface::field("Receipt director ID", &receipt.authority.director_id.0),
    ];
    if let Some(status) = receipt.note_status {
        lines.push(Line::styled(earlier_delivery(status), surface::CONSEQUENCE));
    }
    lines
}
