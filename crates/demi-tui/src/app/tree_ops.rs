use std::collections::HashMap;

use demi_protocol::agent::{AgentRow, Lifecycle, RunStatus};
use demi_protocol::ids::AgentId;

use super::board::safe_inline;
use super::host::{OperationError, OperationResult, TreeOperation, TreeReceipt};
use super::message::{RecoveryOrigin, Severity};
use super::sync::{CompactionOwner, CompactionWait};
use super::tree::{resume_order, row_forest};
use super::{App, Confirmation, ConfirmationKind};
use crate::worker::{ReceiptId, Work, Worker};

impl TreeOperation {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Resume => "Resume tree",
            Self::Interrupt => "Interrupt tree",
            Self::Compact => "Compact tree",
            Self::Park => "Park tree",
            Self::Unpark => "Unpark tree",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Resume => "resume",
            Self::Interrupt => "interrupt",
            Self::Compact => "compact",
            Self::Park => "park",
            Self::Unpark => "unpark",
        }
    }

    fn eligible_label(self) -> &'static str {
        match self {
            Self::Resume => "interrupted or rate-limited agents",
            Self::Interrupt => "live active agents (excluding compaction)",
            Self::Compact => "live idle agents",
            Self::Park => "live idle workers",
            Self::Unpark => "parked workers",
        }
    }
}

/// Uses the registry rows, not navigation's grouping, search or fold state.
/// Missing parents are not inferred from depth, role, workspace or name.
fn subtree<'a>(rows: &'a [AgentRow], root: &'a AgentRow) -> Vec<&'a AgentRow> {
    let ids = row_forest(rows).reachable_ids(&root.id);
    // Keep the original row order for ties in the existing bulk Resume sort.
    rows.iter().filter(|row| ids.contains(&row.id)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TreeScope {
    Subtree,
    WakeSelected,
}

/// The exact scope and names at the moment the menu action is chosen.
pub(crate) struct TreeJob {
    scope: TreeScope,
    pub(super) operation: TreeOperation,
    pub(super) root: AgentId,
    pub(super) name: String,
    pub(super) size: usize,
    pub(super) targets: Vec<(AgentId, String)>,
}

impl TreeJob {
    pub(super) fn label(&self) -> String {
        let name = safe_inline(&self.name);
        match self.scope {
            TreeScope::Subtree => format!("{} at {name}", self.operation.label()),
            TreeScope::WakeSelected => format!("Wake {name}"),
        }
    }
}

pub(super) struct TreeRun {
    key: ReceiptId,
    scope: TreeScope,
    operation: TreeOperation,
    label: String,
    size: usize,
    receipts: usize,
    queued: usize,
    skipped: usize,
    not_attempted: usize,
    refused: usize,
    unconfirmed: usize,
    returned: usize,
    native_queue_warnings: usize,
    held_queue_warnings: usize,
    changed: Vec<String>,
    remaining: HashMap<AgentId, String>,
}

impl App {
    pub(super) fn invoke_tree(&mut self, operation: TreeOperation) {
        self.invoke_scoped_tree(operation, TreeScope::Subtree);
    }

    pub(super) fn invoke_wake(&mut self) {
        self.invoke_scoped_tree(TreeOperation::Unpark, TreeScope::WakeSelected);
    }

    fn invoke_scoped_tree(&mut self, operation: TreeOperation, scope: TreeScope) {
        let Some(root) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|row| &row.id == id))
        else {
            self.notice(Severity::Warning, super::NO_AGENT_SELECTED);
            return;
        };
        if !self.link.connected {
            self.notice(
                Severity::Warning,
                match scope {
                    TreeScope::Subtree => "Tree operations unavailable while offline",
                    TreeScope::WakeSelected => "Cannot wake while offline",
                },
            );
            return;
        }
        if self.tree_run.is_some() {
            self.notice(Severity::Info, "A Tree operation is still in progress");
            return;
        }
        let rows = match scope {
            TreeScope::Subtree => subtree(&self.agents, root),
            TreeScope::WakeSelected => vec![root],
        };
        let size = rows.len();
        let targets = match operation {
            TreeOperation::Resume => resume_order(rows).map(named_target).collect(),
            TreeOperation::Unpark => rows
                .into_iter()
                .filter(|row| matches!(row.lifecycle, Lifecycle::Parked { .. }))
                .map(named_target)
                .collect(),
            TreeOperation::Interrupt | TreeOperation::Compact | TreeOperation::Park => rows
                .into_iter()
                .filter(|row| {
                    row.lifecycle == Lifecycle::Running
                        && row.status != RunStatus::Compacting
                        && !self.compacting.contains_key(&row.id)
                        && match operation {
                            TreeOperation::Interrupt => {
                                row.status.eligible_for_tree_interrupt() || row.open_requests > 0
                            }
                            TreeOperation::Compact | TreeOperation::Park => {
                                row.status == RunStatus::Idle && row.open_requests == 0
                            }
                            _ => unreachable!(),
                        }
                })
                .map(named_target)
                .collect(),
        };
        let job = TreeJob {
            scope,
            operation,
            root: root.id.clone(),
            name: root.name.clone(),
            size,
            targets,
        };
        if job.targets.is_empty() {
            self.notice(
                Severity::Info,
                match scope {
                    TreeScope::Subtree => format!(
                        "{}: no {} ({} skipped)",
                        job.label(),
                        operation.eligible_label(),
                        size
                    ),
                    TreeScope::WakeSelected => format!("{}: not parked", job.label()),
                },
            );
        } else if operation == TreeOperation::Interrupt {
            self.quit_confirmation = Some(Confirmation::new(
                ConfirmationKind::InterruptTree(job),
                None,
            ));
            self.dirty = true;
        } else {
            self.queue_tree(job);
        }
    }

    pub(super) fn queue_tree(&mut self, job: TreeJob) {
        let progress = format!(
            "{}: contacting {} of {}…",
            job.label(),
            job.targets.len(),
            job.size
        );
        self.queue_lifecycle(Work::Tree(job), progress);
    }

    pub(super) fn dispatch_tree(&mut self, worker: &Worker, mut job: TreeJob) {
        self.clear_mutation_progress();
        if !self.link.connected {
            self.notice(
                Severity::Warning,
                format!(
                    "{}: went offline before dispatch; no action taken",
                    job.label()
                ),
            );
            return;
        }
        let operation = job.operation;
        let key = self.receipt_key();
        if operation == TreeOperation::Compact {
            // This batch cannot replace another operation's fence.
            job.targets
                .retain(|(id, _)| !self.compacting.contains_key(id));
            for (id, _) in &job.targets {
                self.compacting.insert(
                    id.clone(),
                    CompactionWait {
                        owner: CompactionOwner::Tree(key),
                        observed_start: false,
                    },
                );
            }
        }
        if job.targets.is_empty() {
            self.notice(
                Severity::Info,
                format!("{}: {} skipped", job.label(), job.size),
            );
            return;
        }
        self.tree_run = Some(TreeRun {
            key,
            scope: job.scope,
            operation,
            label: job.label(),
            size: job.size,
            receipts: 0,
            queued: 0,
            skipped: job.size - job.targets.len(),
            not_attempted: 0,
            refused: 0,
            unconfirmed: 0,
            returned: 0,
            native_queue_warnings: 0,
            held_queue_warnings: 0,
            changed: Vec::new(),
            remaining: job.targets.iter().cloned().collect(),
        });
        let targets = job.targets.into_iter().map(|(id, _)| id).collect();
        for receipt in worker.spawn_tree(key, operation, targets) {
            self.complete_receipt(receipt);
        }
    }

    pub(super) fn tree_progress(&self) -> Option<String> {
        self.tree_run
            .as_ref()
            .map(|run| format!("{}: {} pending", run.label, run.remaining.len()))
    }

    pub(super) fn tree_interrupt_pending(&self, id: &AgentId) -> bool {
        self.tree_run.as_ref().is_some_and(|run| {
            run.operation == TreeOperation::Interrupt && run.remaining.contains_key(id)
        })
    }

    pub(super) fn tree_target_done(
        &mut self,
        batch: ReceiptId,
        id: AgentId,
        result: OperationResult<TreeReceipt>,
    ) {
        let Some(run) = self.tree_run.as_mut().filter(|run| run.key == batch) else {
            return;
        };
        let Some(name) = run.remaining.remove(&id) else {
            return;
        };
        let mut issue = None;
        let mut queue = None;
        match result {
            Ok(TreeReceipt::Applied) => run.receipts += 1,
            Ok(TreeReceipt::Queued) => run.queued += 1,
            Ok(TreeReceipt::InterruptRequested(receipt)) => {
                run.receipts += 1;
                run.returned += receipt.cleared.len();
                run.native_queue_warnings += usize::from(receipt.native_queue_warning.is_some());
                run.held_queue_warnings += usize::from(receipt.held_queue_warning.is_some());
                queue = Some(receipt);
            }
            Ok(TreeReceipt::Skipped(reason)) => {
                run.skipped += 1;
                run.changed.push(match run.scope {
                    TreeScope::Subtree => format!("{name}: {reason}"),
                    TreeScope::WakeSelected => reason,
                });
            }
            Err(error) => {
                let (title, verb) = match run.scope {
                    TreeScope::Subtree => (format!("{} — {name}", run.label), run.operation.verb()),
                    TreeScope::WakeSelected => (run.label.clone(), "wake"),
                };
                let origin = RecoveryOrigin::Mutation(verb, id.clone());
                match &error {
                    OperationError::NotAttempted(_) => run.not_attempted += 1,
                    OperationError::Refused(_) => run.refused += 1,
                    OperationError::Unconfirmed(_) => run.unconfirmed += 1,
                }
                issue = Some((title, origin, error));
            }
        }
        let finished = run.remaining.is_empty();
        if run.operation == TreeOperation::Compact {
            self.release_compaction(&id, CompactionOwner::Tree(batch));
        }
        if let Some(receipt) = queue {
            self.queue_receipt(&id, "interrupt", receipt);
        }
        if let Some((title, origin, error)) = issue {
            match error {
                OperationError::NotAttempted(reason) => self.operation_issue(
                    origin,
                    Severity::Error,
                    format!("{title} not attempted"),
                    reason,
                ),
                OperationError::Refused(reason) => self.operation_issue(
                    origin,
                    Severity::Error,
                    format!("{title} refused"),
                    reason,
                ),
                OperationError::Unconfirmed(reason) => self.recovery(
                    origin,
                    Severity::Error,
                    format!("{title} not confirmed"),
                    format!(
                        "{reason}. Inspect this agent before trying again. Demi did not retry."
                    ),
                ),
            }
        }
        if finished && let Some(run) = self.tree_run.take() {
            let outcome = match run.operation {
                TreeOperation::Interrupt => "requested",
                TreeOperation::Unpark => "started",
                TreeOperation::Park => "parked",
                _ => "confirmed",
            };
            let mut summary = match run.scope {
                TreeScope::WakeSelected if run.receipts == 1 => {
                    format!("{}: started without a prompt", run.label)
                }
                TreeScope::WakeSelected if run.queued == 1 => {
                    format!("{}: queued for capacity", run.label)
                }
                TreeScope::WakeSelected if run.skipped == 1 => format!("{}: skipped", run.label),
                _ => format!(
                    "{}: {} of {} {outcome}, {} skipped",
                    run.label, run.receipts, run.size, run.skipped
                ),
            };
            if run.queued != 0 && run.scope == TreeScope::Subtree {
                summary.push_str(&format!(", {} queued for capacity", run.queued));
            }
            if run.not_attempted != 0 {
                summary.push_str(&format!(", {} not attempted", run.not_attempted));
            }
            let failed = run.not_attempted + run.refused + run.unconfirmed;
            if run.refused + run.unconfirmed != 0 {
                summary.push_str(&format!(
                    ", {} refused, {} not confirmed",
                    run.refused, run.unconfirmed
                ));
            }
            if failed != 0 {
                summary.push_str("; see Issue details");
            }
            if run.returned != 0 {
                summary.push_str(&format!(
                    "; {} queued message(s) returned to their drafts",
                    run.returned
                ));
            }
            if run.native_queue_warnings != 0 {
                summary.push_str(&format!(
                    "; queue entries with unknown senders omitted for {} agent(s); see Issue details",
                    run.native_queue_warnings
                ));
            }
            if run.held_queue_warnings != 0 {
                summary.push_str(&format!(
                    "; compaction input still held for {} agent(s); see Issue details",
                    run.held_queue_warnings
                ));
            }
            if !run.changed.is_empty() {
                let reason = run.changed.join("; ");
                summary.push_str(&match run.scope {
                    TreeScope::Subtree => format!("; skips at apply: {reason}"),
                    TreeScope::WakeSelected => format!(": {reason}"),
                });
            }
            let severity = match (
                run.receipts + run.queued,
                failed + run.native_queue_warnings + run.held_queue_warnings,
            ) {
                (_, 0) => Severity::Info,
                (0, _) => Severity::Error,
                _ => Severity::Warning,
            };
            self.notice(severity, summary);
        }
        self.dirty = true;
    }
}

fn named_target(row: &AgentRow) -> (AgentId, String) {
    (row.id.clone(), safe_inline(&row.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::row;

    #[test]
    fn tree_resume_keeps_registry_order_for_tied_targets() {
        let agent = |id, parent: Option<&str>| {
            let mut row = row(id);
            row.parent_id = parent.map(Into::into);
            row.lifecycle = Lifecycle::Interrupted { reason: None };
            row
        };
        let rows = [
            agent("grandchild", Some("child")),
            agent("peer", None),
            agent("root", None),
            agent("child", Some("root")),
        ];
        let targets: Vec<_> = resume_order(subtree(&rows, &rows[2]))
            .map(|r| r.id.0.as_str())
            .collect();
        assert_eq!(targets, ["grandchild", "root", "child"]);
    }
}
