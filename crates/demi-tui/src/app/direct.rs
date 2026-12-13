//! Owner project authority. Viewing a branch is not authority to write to it.
//! Only a correlated daemon receipt can finish a transfer; refreshing is a read.
use std::collections::{HashMap, VecDeque};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use demi_protocol::{
    agent::Role,
    authority::{
        AuthorityFence, ConfirmedOutcome, HandbackParams, MAX_RETURN_NOTE_BYTES as NOTE_LIMIT,
        ProjectAuthority, ProjectAuthorityParams, ProjectAuthorityResult, ProjectHandler,
        ReturnNoteStatus, TakeParams, TransferDisposition, TransferReceipt,
    },
    ids::{AgentId, RequestId},
};
use demi_render::theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    text::{Line, Span},
    widgets::{Clear, Paragraph, Wrap},
};

use super::{
    App, Focus, InputOwner, OperationError, OperationResult, Submission,
    board::safe_inline,
    message::{RecoveryOrigin, Severity},
    tree::row_forest,
};
use crate::{
    editor::{Editor, Outcome, draw_inline},
    operation_id,
    worker::Work,
};

#[cfg(test)]
#[path = "direct_tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct DirectWork {
    pub(super) supported: bool,
    pub(super) fresh: bool,
    sequence: u64,
    epoch: u64,
    due: Option<ReadAuthority>,
    after_reconnect: VecDeque<ReadAuthority>,
    reconcile_after_snapshot: bool,
    answer_baseline: Option<AnswerBaseline>,
    send_baseline: Option<(AgentId, AuthorityFence, u64)>,
    return_notes: HashMap<AgentId, (ProjectAuthority, String)>,
    transfers: HashMap<AgentId, Transfer>,
    // Hold stale paints while the push/snapshot catches up to an acknowledged revision.
    observed: HashMap<AgentId, ProjectAuthority>,
    // Local correlation and a lower bound only; a receipt is not current authority.
    last_receipt: HashMap<AgentId, (String, u64)>,
    dialog: Option<Dialog>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Intent {
    Take,
    Handback,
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
    Take(TakeParams),
    Handback(HandbackParams),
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
    return_copy: Option<ReturnCopy>,
}

impl Transfer {
    fn matches_receipt(&self, receipt: &TransferReceipt) -> bool {
        receipt.operation_id == self.operation_id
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

#[derive(Clone)]
struct ReturnCopy {
    outcome: Option<ConfirmedOutcome>,
    note: String,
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
    intent: Intent,
    epoch: u64,
    before: ProjectAuthority,
    requests: Vec<RequestId>,
    outcome: Option<ConfirmedOutcome>,
    note: String,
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
    Editing(Review, Box<Editor>),
    Progress {
        from_review: bool,
    },
    Evidence {
        receipt: Option<TransferReceipt>,
        message: String,
    },
    Returned(TransferReceipt, Option<ReturnCopy>),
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
            ProjectHandler::Director => Some("View only · Space p d to work directly"),
            ProjectHandler::Owner if self.pending_project_request(&authority.lead_id).is_some() => {
                Some("Request pending · Enter in chat")
            }
            ProjectHandler::Owner => None,
        }
    }

    pub(super) fn direct_send_fence(&mut self, id: &AgentId) -> Option<Option<AuthorityFence>> {
        if let Some(reason) = self.direct_send_block(id) {
            self.notice(Severity::Warning, reason);
            return None;
        }
        let current = self.direct_ready_authority(id).as_ref().map(fence);
        if let Some(current) = &current
            && !self
                .direct
                .send_baseline
                .as_ref()
                .is_some_and(|(at, painted, epoch)| {
                    at == id && painted == current && *epoch == self.direct.epoch
                })
        {
            self.notice(
                Severity::Warning,
                "Review the current handler before sending; draft kept",
            );
            return None;
        }
        Some(current)
    }

    pub(super) fn direct_clear_composer_paint(&mut self) {
        self.direct.send_baseline = None;
    }

    pub(super) fn direct_paint_composer(&mut self, id: &AgentId) {
        if self.input_owner() != InputOwner::Pane || self.selected.as_ref() != Some(id) {
            return;
        }
        self.direct.send_baseline = self
            .direct_ready_authority(id)
            .map(|a| (id.clone(), fence(&a), self.direct.epoch));
    }

    pub(super) fn direct_valid_send_fence(&self, submission: &Submission) -> bool {
        self.direct_send_block(&submission.id).is_none()
            && self
                .direct_ready_authority(&submission.id)
                .as_ref()
                .map(fence)
                == submission.authority
    }

    pub(super) fn direct_transfer_dispatchable(&self, lead: &AgentId, operation_id: &str) -> bool {
        self.direct.transfers.get(lead).is_some_and(|op| {
            op.operation_id == operation_id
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

    pub(super) fn can_work_directly(&self) -> bool {
        self.direct_project_target()
            .and_then(|id| self.direct_ready_authority(&id))
            .is_some_and(|a| a.handler == ProjectHandler::Director)
    }

    pub(super) fn can_hand_back(&self) -> bool {
        self.direct_project_target()
            .and_then(|id| self.direct_ready_authority(&id))
            .is_some_and(|a| a.handler == ProjectHandler::Owner)
    }

    pub(super) fn open_work_directly(&mut self) {
        self.open_direct(Intent::Take);
    }

    pub(super) fn open_hand_back(&mut self) {
        self.open_direct(Intent::Handback);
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
        self.open_direct(Intent::Details);
    }

    fn open_direct(&mut self, intent: Intent) {
        let Some(lead) = self.direct_project_target() else {
            self.notice(Severity::Warning, "Choose a project lead first");
            return;
        };
        if !self.direct.supported {
            self.notice(
                Severity::Warning,
                "Project transfers are unavailable on this connection",
            );
            return;
        }
        self.clear_leader();
        self.dismiss_pickers();
        self.direct_query(lead, intent);
    }

    pub(super) fn exit_handback_notes(&self) -> Vec<AgentId> {
        let mut leads: Vec<_> = self
            .direct
            .return_notes
            .iter()
            .filter(|(_, (_, note))| !note.trim().is_empty())
            .map(|(lead, _)| lead.clone())
            .collect();
        leads.sort_by(|a, b| a.0.cmp(&b.0));
        leads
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
        self.direct
            .due
            .take()
            .or_else(|| self.direct.after_reconnect.pop_front())
            .map(Work::ProjectAuthority)
    }

    pub(super) fn direct_snapshot(&mut self, supported: bool) {
        // A mismatched/older server after reconnect must not make a previously
        // enforced branch writable without a fresh authority fence.
        self.direct.supported |= supported;
        self.direct.fresh = supported && self.link.connected;
        if supported && std::mem::take(&mut self.direct.reconcile_after_snapshot) {
            self.direct.after_reconnect.extend(
                self.direct
                    .transfers
                    .iter()
                    .filter(|(_, op)| matches!(op.phase, TransferPhase::Check(_)))
                    .map(|(lead, op)| ReadAuthority {
                        params: ProjectAuthorityParams {
                            lead_id: lead.clone(),
                            operation_id: Some(op.operation_id.clone()),
                        },
                        sequence: 0,
                        intent: Intent::Details,
                        expected: None,
                    }),
            );
        }
    }

    pub(super) fn direct_disconnected(&mut self) {
        self.direct.fresh = false;
        self.direct.epoch = self.direct.epoch.wrapping_add(1);
        self.direct.due = None;
        self.direct.after_reconnect.clear();
        self.direct.reconcile_after_snapshot = true;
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
        if request.intent == Intent::Details {
            let current = authority.filter(|a| observed && self.direct_at_least_observed(a));
            let mut message = if let Some(a) = current {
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
            self.direct_screen(lead, Screen::Evidence { receipt, message });
            return;
        }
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
            || (request.intent == Intent::Take) != (authority.handler == ProjectHandler::Director)
        {
            self.link.lists_due = true;
            self.direct_screen(lead, Screen::Evidence { receipt, message: "Scope or handler changed. Close and reopen the intended action after checking.".into() });
        } else {
            let note = self
                .direct
                .return_notes
                .get(lead)
                .filter(|(baseline, _)| baseline == &authority)
                .map_or_else(String::new, |(_, note)| note.clone());
            self.direct_screen(
                lead,
                Screen::Review(Review {
                    intent: request.intent,
                    epoch: self.direct.epoch,
                    before: authority,
                    requests: data.pending_requests,
                    outcome: data.confirmed_outcome,
                    note,
                }),
            );
        }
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

    fn remember_direct_receipt(&mut self, receipt: &TransferReceipt) -> Option<ReturnCopy> {
        let lead = &receipt.authority.lead_id;
        let transfer = self
            .direct
            .transfers
            .remove(lead)
            .expect("matching transfer");
        self.direct.last_receipt.insert(
            lead.clone(),
            (receipt.operation_id.clone(), receipt.authority.revision),
        );
        if matches!(receipt.disposition, TransferDisposition::Applied)
            && self
                .direct
                .return_notes
                .get(lead)
                .is_some_and(|(before, _)| before == &transfer.before)
        {
            self.direct.return_notes.remove(lead);
        }
        transfer.return_copy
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

    fn begin_direct_transfer(&mut self, review: Review) {
        let lead = review.before.lead_id.clone();
        if review.epoch != self.direct.epoch
            || self.direct_ready_authority(&lead).as_ref() != Some(&review.before)
        {
            self.direct_screen(
                &lead,
                Screen::Evidence {
                    receipt: None,
                    message:
                        "Authority changed. Nothing submitted. Check status and open a new preview."
                            .into(),
                },
            );
            return;
        }
        if review.intent == Intent::Handback && review.note.trim().is_empty() {
            self.direct_screen(&lead, Screen::Editing(review, Box::new(Editor::new(""))));
            return;
        }
        if review.intent == Intent::Handback
            && (review.note.len() > NOTE_LIMIT || self.pending_project_request(&lead).is_some())
        {
            self.direct_screen(
                &lead,
                Screen::Evidence {
                    receipt: None,
                    message:
                        "The handback preview changed or the note is too long. Nothing submitted."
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
        let director_id = review.before.director_id.clone();
        let expected_revision = review.before.revision;
        let return_copy = (review.intent == Intent::Handback).then(|| ReturnCopy {
            outcome: review.outcome.clone(),
            note: review.note.clone(),
        });
        let command = match review.intent {
            Intent::Take => TransferCommand::Take(TakeParams {
                lead_id: lead.clone(),
                director_id,
                expected_revision,
                operation_id: operation_id.clone(),
                expected_open_request_id: review.requests.first().cloned(),
            }),
            Intent::Handback => TransferCommand::Handback(HandbackParams {
                lead_id: lead.clone(),
                director_id,
                expected_revision,
                operation_id: operation_id.clone(),
                expected_outcome_id: review.outcome.map(|o| o.request_id),
                note: review.note,
            }),
            Intent::Details => return,
        };
        if !self.queue(Work::ProjectTransfer {
            lead: lead.clone(),
            operation_id: operation_id.clone(),
            command,
        }) {
            self.direct_screen(
                &lead,
                Screen::Evidence {
                    receipt: None,
                    message: "Another local operation is pending. Nothing submitted.".into(),
                },
            );
            return;
        }
        self.direct.transfers.insert(
            lead.clone(),
            Transfer {
                before: review.before,
                operation_id,
                phase: TransferPhase::Submitted,
                return_copy,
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
                let return_copy = self.remember_direct_receipt(&receipt);
                match &receipt.disposition {
                    TransferDisposition::Applied
                        if !observed || !self.direct_receipt_in_scope(&receipt) =>
                    {
                        Screen::Evidence {
                            receipt: Some(receipt),
                            message: "Transfer applied at the recorded revision. Check the current handler separately.".into(),
                        }
                    }
                    TransferDisposition::Applied
                        if receipt.authority.handler == ProjectHandler::Director =>
                    {
                        self.notice(Severity::Info, format!("{} returned.", self.agent_name(&lead)));
                        if in_review {
                            Screen::Returned(receipt, return_copy)
                        } else {
                            Screen::Evidence {
                                receipt: Some(receipt),
                                message: "Handback confirmed at the recorded revision.".into(),
                            }
                        }
                    }
                    TransferDisposition::Applied => {
                        self.notice(
                            Severity::Info,
                            format!(
                                "Takeover confirmed for {} at revision {}. No answer or prompt submitted.",
                                self.agent_name(&lead), receipt.authority.revision
                            ),
                        );
                        if !for_operation {
                            return;
                        }
                        if in_review {
                            self.dismiss_project_desk();
                            self.selected = Some(lead.clone());
                            self.focus = Focus::Transcript;
                            self.direct.dialog = None;
                            return;
                        }
                        Screen::Evidence {
                            receipt: Some(receipt),
                            message: "Takeover confirmed. No answer or prompt submitted.".into(),
                        }
                    }
                    TransferDisposition::Refused { reason } => Screen::Evidence {
                        receipt: Some(receipt.clone()),
                        message: format!("Transfer refused: {reason}. Nothing submitted to chat."),
                    },
                }
            }
            Err(OperationError::NotAttempted(reason)) | Err(OperationError::Refused(reason)) => {
                self.direct.transfers.remove(&lead);
                Screen::Evidence {
                    receipt: None,
                    message: format!("Transfer did not apply: {reason}"),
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
        if let Screen::Editing(_, editor) = &mut dialog.screen {
            if press
                && (key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL))
            {
                let text = editor.text();
                if key.code != KeyCode::Esc && text.len() > NOTE_LIMIT {
                    self.notice(Severity::Warning, "Return note must be at most 4096 bytes");
                    return true;
                }
                let Screen::Editing(mut review, _) =
                    std::mem::replace(&mut dialog.screen, Screen::Loading)
                else {
                    unreachable!()
                };
                if key.code != KeyCode::Esc {
                    self.direct
                        .return_notes
                        .insert(lead.clone(), (review.before.clone(), text.clone()));
                    review.note = text;
                }
                self.direct_screen(&lead, Screen::Review(review));
            } else if plain && key.code == KeyCode::Enter {
                editor.paste("\n");
            } else if let Outcome::Yank(text) = editor.handle_key(key) {
                self.yank(text);
            }
            return true;
        }
        match key.code {
            KeyCode::Esc if press => {
                let dialog = self.direct.dialog.take().expect("open direct dialog");
                let returned = matches!(&dialog.screen, Screen::Returned(receipt, _)
                    if self.direct_receipt_in_scope(receipt));
                self.direct.due = None;
                if returned && !self.desk_is_open() {
                    self.open_project_desk();
                }
            }
            KeyCode::Up | KeyCode::Char('k') if plain => {
                dialog.scroll = dialog.scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') if plain => {
                dialog.scroll = dialog.scroll.saturating_add(1)
            }
            KeyCode::PageUp if plain => dialog.scroll = dialog.scroll.saturating_sub(6),
            KeyCode::PageDown if plain => dialog.scroll = dialog.scroll.saturating_add(6),
            KeyCode::Enter | KeyCode::Char('e')
                if press && plain && (dialog.painted || key.code == KeyCode::Char('e')) =>
            {
                match &dialog.screen {
                    Screen::Review(review)
                        if review.intent == Intent::Handback
                            && !review.requests.is_empty()
                            && key.code == KeyCode::Enter =>
                    {
                        let request = review.requests[0].clone();
                        self.open_exact_direct_request(&request);
                    }
                    Screen::Review(_) => {
                        let Screen::Review(review) =
                            std::mem::replace(&mut dialog.screen, Screen::Loading)
                        else {
                            unreachable!()
                        };
                        if key.code == KeyCode::Char('e') {
                            if review.intent == Intent::Handback && review.requests.is_empty() {
                                let editor = Box::new(Editor::new(&review.note));
                                self.direct_screen(&lead, Screen::Editing(review, editor));
                            } else {
                                self.direct_screen(&lead, Screen::Review(review));
                            }
                        } else {
                            self.begin_direct_transfer(review);
                        }
                    }
                    Screen::Evidence { .. } | Screen::Returned(..)
                        if key.code == KeyCode::Enter =>
                    {
                        self.direct_query(lead, Intent::Details)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn direct_paste(&mut self, text: &str) {
        if let Some(Dialog {
            screen: Screen::Editing(_, editor),
            ..
        }) = &mut self.direct.dialog
        {
            editor.paste(text);
            self.dirty = true;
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
        let stale_review = matches!(&dialog.screen, Screen::Review(review) if review.epoch != self.direct.epoch
            || self.direct_ready_authority(&dialog.lead).as_ref() != Some(&review.before));
        let (title, text, mut hint) = dialog_copy(
            &dialog.screen,
            &lead,
            transfer,
            self.link.connected,
            matches!(&dialog.screen, Screen::Returned(receipt, _) if self.direct_receipt_in_scope(receipt)),
            |id| safe_inline(&self.agent_name(id)),
        );
        let [heading, body, hint_row] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(available);
        frame.render_widget(Clear, available);
        frame.render_widget(Paragraph::new(Line::styled(title, theme::ACCENT)), heading);
        let text = format!(
            "Scope: {} / {}\n{text}",
            safe_inline(&self.agent_name(&dialog.lead)),
            safe_inline(&dialog.lead.0)
        );
        let dialog = self.direct.dialog.as_mut().expect("visible dialog");
        dialog.painted = available.height >= 8 && available.width >= 30;
        if dialog.text_area != body {
            dialog.viewed_rows = 0;
            dialog.scroll = 0;
        }
        dialog.text_area = body;
        if let Screen::Editing(_, editor) = &mut dialog.screen {
            let [copy, input] =
                Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(body);
            frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), copy);
            if let Some(cursor) = draw_inline(editor, input, frame.buffer_mut()) {
                frame.set_cursor_position(cursor);
            }
        } else {
            let lines: Vec<_> = text
                .split('\n')
                .flat_map(|line| {
                    demi_render::wrap::wrap_line(
                        Line::raw(line.to_owned()),
                        usize::from(body.width),
                    )
                })
                .collect();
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
            if matches!(&dialog.screen, Screen::Review(review) if review.intent == Intent::Take || (review.requests.is_empty() && !review.note.trim().is_empty()))
                && dialog.viewed_rows < lines.len()
            {
                hint = "Scroll to review · Esc cancel";
                dialog.painted = false;
            }
            frame.render_widget(Paragraph::new(lines).scroll((dialog.scroll, 0)), body);
        }
        if stale_review {
            hint = "Stale preview · Esc close";
            dialog.painted = false;
        }
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(hint, theme::MUTED))),
            hint_row,
        );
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

fn handler_name(handler: ProjectHandler) -> &'static str {
    match handler {
        ProjectHandler::Director => "Director",
        ProjectHandler::Owner => "You",
    }
}

fn note_status(status: Option<&ReturnNoteStatus>) -> &'static str {
    match status {
        Some(ReturnNoteStatus::Queued) => "Note queued, not acknowledged.",
        Some(ReturnNoteStatus::Acknowledged) => "Note acknowledged by the director session.",
        Some(ReturnNoteStatus::Unconfirmed) | None => "Note acknowledgement is unconfirmed.",
    }
}

fn dialog_copy(
    screen: &Screen,
    lead: &str,
    transfer: Option<&Transfer>,
    connected: bool,
    return_in_scope: bool,
    name: impl Fn(&AgentId) -> String,
) -> (String, String, &'static str) {
    let operation = || {
        transfer.map_or_else(String::new, |op| {
            format!(
                "Operation: {}\nLast confirmed: {} · rev {}\n",
                op.operation_id,
                handler_name(op.before.handler),
                op.before.revision
            )
        })
    };
    match screen {
        Screen::Loading => (
            "Check project".into(),
            format!("{lead}\nReading authority and open requests…\nThis is a read, not a retry."),
            "Esc close",
        ),
        Screen::Review(review) if review.intent == Intent::Take => (
            format!("Take {lead}?"),
            format!(
                "{} → You · revision {}\n\nYou handle this lead and its branch. Other projects stay with their director.\n\n{} open request(s){}\nNo answer or chat message is sent.\n\nEarlier actions may still finish. Direct work ends only with confirmed handback.",
                name(&review.before.director_id),
                review.before.revision,
                review.requests.len(),
                review
                    .requests
                    .first()
                    .map_or_else(String::new, |id| format!(" · {}", safe_inline(&id.0)))
            ),
            "Enter take · Esc cancel",
        ),
        Screen::Review(review) if !review.requests.is_empty() => (
            "Return paused".into(),
            format!(
                "{lead} · You handling\n\n{} open request(s). Review the exact pending request before returning this branch. Giving up focus does not answer it.\n\nRequest: {}",
                review.requests.len(),
                safe_inline(&review.requests[0].0)
            ),
            "Enter review request · Esc stay direct",
        ),
        Screen::Review(review) => (
            format!("Hand back {lead}?"),
            format!(
                "You → {} · revision {}\n\n{}\n\nNext instruction\n{}\n\nDraft and transcript stay here. No replay. You keep authority until confirmed.",
                name(&review.before.director_id),
                review.before.revision,
                decision(review.outcome.as_ref(), &name),
                if review.note.trim().is_empty() {
                    "(add a short instruction)".into()
                } else {
                    safe_body(&review.note)
                }
            ),
            if review.note.trim().is_empty() {
                "e edit note · Esc stay direct"
            } else {
                "Enter return · e edit · Esc cancel"
            },
        ),
        Screen::Editing(review, _) => (
            format!("Edit return note · {lead}"),
            format!(
                "To {} · not chat\nOnly the instruction is editable.",
                name(&review.before.director_id)
            ),
            "Ctrl+s preview · Esc cancel",
        ),
        Screen::Progress { .. } => (
            if connected {
                "Switching…".into()
            } else {
                "Check transfer".into()
            },
            format!(
                "{lead}\n{}\n{}\nAnswer and send held. No automatic retry.",
                operation(),
                if connected {
                    "Waiting for the daemon receipt; earlier work may still finish."
                } else {
                    "Connection lost before confirmation. Current handler not verified."
                }
            ),
            "Esc browse without changing authority",
        ),
        Screen::Evidence { receipt, message } => (
            "Transfer details".into(),
            format!(
                "{lead}\n{}{}\n{}{}",
                operation(),
                safe_body(message),
                receipt.as_ref().map_or_else(String::new, receipt_details),
                transfer
                    .and_then(|op| match &op.phase {
                        TransferPhase::Check(reason) => Some(format!("\n{}", safe_body(reason))),
                        _ => None,
                    })
                    .unwrap_or_default()
            ),
            "Enter check status · Esc close",
        ),
        Screen::Returned(receipt, copy) => (
            if return_in_scope {
                format!("{lead} returned")
            } else {
                "Transfer details".into()
            },
            format!(
                "{}\nDrafts stay with their original chats. No transcript replay.\n\n{}{}",
                if return_in_scope {
                    "Return confirmed."
                } else {
                    "Return recorded. Check the current handler separately."
                },
                receipt_details(receipt),
                copy.as_ref().map_or_else(String::new, |copy| format!(
                    "\n{}\n\nNext instruction\n{}\n\n",
                    decision(copy.outcome.as_ref(), &name),
                    safe_body(&copy.note)
                )),
            ),
            if return_in_scope {
                "Enter check note · Esc Desk"
            } else {
                "Enter check status · Esc close"
            },
        ),
    }
}

fn decision(outcome: Option<&ConfirmedOutcome>, name: &impl Fn(&AgentId) -> String) -> String {
    outcome.map_or_else(
        || "No confirmed decision to include.".into(),
        |o| {
            format!(
                "Confirmed decision · {} / {}\n{}",
                name(&o.agent_id),
                safe_inline(&o.request_id.0),
                safe_body(&o.text)
            )
        },
    )
}

fn receipt_details(receipt: &TransferReceipt) -> String {
    let disposition = match &receipt.disposition {
        TransferDisposition::Applied => "Applied".to_owned(),
        TransferDisposition::Refused { reason } => format!("Refused: {}", safe_inline(reason)),
    };
    format!(
        "Recorded operation: {}\n{disposition} · {} · rev {}\nReceipt director ID: {}\n{}\n",
        safe_inline(&receipt.operation_id),
        handler_name(receipt.authority.handler),
        receipt.authority.revision,
        safe_inline(&receipt.authority.director_id.0),
        if receipt.note_status.is_some()
            || matches!(receipt.disposition, TransferDisposition::Applied)
                && receipt.authority.handler == ProjectHandler::Director
        {
            note_status(receipt.note_status.as_ref())
        } else {
            ""
        }
    )
}

fn safe_body(text: &str) -> String {
    text.split('\n')
        .map(safe_inline)
        .collect::<Vec<_>>()
        .join("\n")
}
