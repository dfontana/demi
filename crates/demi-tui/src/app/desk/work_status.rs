//! Advisory Desk evidence: current process state, descendant activity and a
//! historical turn settlement are different facts. None grants or changes
//! ownership, proves delivery, or says whether work is safe to delete.
use std::collections::{HashMap, HashSet};

use demi_protocol::agent::{
    AgentRow, Lifecycle, ReportOutcome, RunStatus, SettledTurnSummary, StopReason,
};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::AgentId;

use crate::app::{chat_details::session_status, tree::ChatRow};

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum BranchWork {
    #[default]
    Clear,
    Pending,
    Attached,
    Active,
    Blocked,
}

impl BranchWork {
    fn label(self) -> Option<&'static str> {
        match self {
            Self::Clear => None,
            Self::Pending => Some("Worker pending"),
            Self::Attached => Some("Worker attached"),
            Self::Active => Some("Worker active"),
            Self::Blocked => Some("Worker blocked"),
        }
    }
}

fn row_work(row: &AgentRow, awaiting_owner: bool) -> BranchWork {
    use BranchWork as W;
    if awaiting_owner || row.open_requests > 0 || row.workspace_stale {
        return W::Blocked;
    }
    match row.lifecycle {
        Lifecycle::Starting => W::Active,
        Lifecycle::Running if row.status.is_working() || row.status == RunStatus::Starting => {
            W::Active
        }
        Lifecycle::Running if row.status != RunStatus::Idle => W::Blocked,
        Lifecycle::Interrupted { .. }
        | Lifecycle::Failed { .. }
        | Lifecycle::Stopped(StopReason::RateLimited { .. }) => W::Blocked,
        Lifecycle::Attached => W::Attached,
        Lifecycle::Queued => W::Pending,
        _ if row.held > 0 || !row.queued.is_empty() => W::Pending,
        _ if row.last_settled_turn.is_some_and(|turn| {
            matches!(
                turn.status,
                TurnStatus::Error | TurnStatus::Interrupted | TurnStatus::RateLimited
            )
        }) =>
        {
            W::Blocked
        }
        _ => W::Clear,
    }
}

/// Parent-first verified tree, walked once in reverse. Descendant facts roll
/// up through actual registered parent edges, including collapsed subtrees.
pub(super) fn descendant_work<'a>(
    tree: &[ChatRow<'a>],
    owner_requests: &HashSet<&AgentId>,
) -> HashMap<&'a AgentId, BranchWork> {
    let mut work = HashMap::new();
    for member in tree.iter().rev().filter(|member| member.root.is_some()) {
        let row = member.row;
        let Some(parent) = row.parent_id.as_ref() else {
            continue;
        };
        let branch = row_work(row, owner_requests.contains(&row.id))
            .max(work.get(&row.id).copied().unwrap_or_default());
        if branch != BranchWork::Clear {
            work.entry(parent)
                .and_modify(|prior| *prior = branch.max(*prior))
                .or_insert(branch);
        }
    }
    work
}

pub(super) struct DeskWork {
    pub(super) label: String,
    priority: Priority,
    turn: Option<SettledTurnSummary>,
    pub(super) workspace_cue: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Priority {
    Ordinary,
    History,
    Current,
}

pub(super) struct WorkSelection {
    pub(super) state: String,
    pub(super) turn: Option<String>,
}

impl DeskWork {
    pub(super) fn from_row(
        row: &AgentRow,
        branch: BranchWork,
        current: bool,
        snapshot_stale: bool,
        attention: bool,
    ) -> Self {
        let turn = row.last_settled_turn.filter(|_| current);
        let ordinary = matches!(
            row.lifecycle,
            Lifecycle::Parked { .. } | Lifecycle::Stopped(StopReason::User) | Lifecycle::Exited
        ) || (row.lifecycle == Lifecycle::Running && row.status == RunStatus::Idle);
        let activity = session_status(row);
        use Priority as P;
        let (label, priority) = if snapshot_stale {
            ("Status unknown".into(), P::Current)
        } else if !ordinary {
            (activity, P::Current)
        } else if row.workspace_stale {
            ("Workspace stale".into(), P::Current)
        } else if row.held > 0 || !row.queued.is_empty() {
            (
                if row.held > 0 {
                    "Input held"
                } else {
                    "Input queued"
                }
                .into(),
                P::Current,
            )
        } else if let Some(label) = current.then(|| branch.label()).flatten() {
            (label.into(), P::Current)
        } else if let Some(label) = turn.and_then(report_issue) {
            (label.into(), P::History)
        } else if let Some(turn) = turn.filter(|turn| !attention || turn.status != TurnStatus::Done)
        {
            let label = match turn.status {
                TurnStatus::Done => "Last turn done",
                TurnStatus::Error => "Last turn failed",
                TurnStatus::Aborted => "Last turn aborted",
                TurnStatus::Interrupted => "Last: interrupted",
                TurnStatus::RateLimited => "Last: rate limited",
            };
            (label.into(), P::History)
        } else if activity == "idle" {
            ("Idle".into(), P::Ordinary)
        } else {
            (activity, P::Ordinary)
        };
        let workspace_cue = if current && row.workspace_stale {
            Some("Workspace stale; integration not checked".into())
        } else if current
            && row.workspace_creator.as_ref() == Some(&row.id)
            && row.workspace_id.is_some()
            && row.workspace_base.is_some()
            && row.jj_workspace.is_some()
        {
            row.diffstat.filter(|stat| stat.files > 0).map(|stat| {
                let noun = if stat.files == 1 { "file" } else { "files" };
                format!(
                    "Last sampled: {} changed {noun}; integration not checked",
                    stat.files
                )
            })
        } else {
            None
        };
        Self {
            label,
            priority,
            turn,
            workspace_cue,
        }
    }

    pub(super) fn emphasis(&self) -> bool {
        self.priority != Priority::Ordinary
    }

    pub(super) fn report_issue(&self) -> bool {
        self.priority == Priority::History && self.turn.and_then(report_issue).is_some()
    }

    pub(super) fn exceptional_turn(&self) -> Option<&str> {
        (self.priority == Priority::History
            && self
                .turn
                .is_some_and(|turn| turn.status != TurnStatus::Done))
        .then_some(self.label.as_str())
    }

    pub(super) fn qualifier(&self, row: &AgentRow) -> String {
        if self.priority == Priority::History && row.lifecycle != Lifecycle::Running {
            session_status(row)
        } else {
            String::new()
        }
    }

    pub(super) fn selection(&self, row: &AgentRow) -> Option<WorkSelection> {
        (self.emphasis() || self.turn.is_some()).then(|| WorkSelection {
            state: if self.priority == Priority::Current {
                self.label.clone()
            } else {
                session_status(row)
            },
            turn: self.turn.map(|turn| {
                if turn.status == TurnStatus::Done
                    && turn.report_outcome.is_none()
                    && row
                        .project_authority
                        .as_ref()
                        .is_some_and(|proof| proof.lead_id == row.id)
                {
                    format!("Turn #{}: done · no verified report", turn.turn)
                } else {
                    turn_summary(turn)
                }
            }),
        })
    }
}

fn report_issue(turn: SettledTurnSummary) -> Option<&'static str> {
    match (turn.status, turn.report_outcome) {
        (TurnStatus::Done, Some(ReportOutcome::Missing)) => Some("Report missing"),
        (TurnStatus::Done, Some(ReportOutcome::Blocked)) => Some("Report blocked"),
        _ => None,
    }
}

fn turn_summary(turn: SettledTurnSummary) -> String {
    let status = match (turn.status, turn.report_outcome) {
        (TurnStatus::Done, Some(ReportOutcome::Missing)) => "report missing",
        (TurnStatus::Done, Some(ReportOutcome::Blocked)) => "report blocked",
        (TurnStatus::Done, _) => "done",
        (TurnStatus::Aborted, _) => "aborted",
        (TurnStatus::Error, _) => "failed",
        (TurnStatus::Interrupted, _) => "interrupted",
        (TurnStatus::RateLimited, _) => "rate limited",
    };
    format!("Last turn #{}: {status}", turn.turn)
}
