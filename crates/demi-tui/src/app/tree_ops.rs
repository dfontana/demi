use std::collections::HashMap;

use demi_protocol::agent::{AgentRow, Lifecycle, Role, RunStatus};
use demi_protocol::ids::AgentId;
use demi_render::theme;
use ratatui::text::{Line, Span};

use super::board::safe_inline;
use super::host::{OperationError, OperationResult, TreeOperation, TreeReceipt};
use super::message::{RecoveryOrigin, Severity};
use super::surface;
use super::sync::{CompactionOwner, CompactionWait};
use super::tree::{resume_order, row_forest, status_label};
use super::{App, ConfirmationKind};
use crate::worker::{ReceiptId, Work, Worker};

impl TreeOperation {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Resume => "Resume tree",
            Self::Interrupt => "Interrupt tree",
            Self::Compact => "Compact tree",
            Self::Park => "Park tree",
            Self::Unpark => "Wake tree",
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
}

/// Uses the registry rows, not navigation's grouping, search or fold state.
/// Missing parents are not inferred from depth, role, workspace or name.
fn subtree<'a>(rows: &'a [AgentRow], root: &'a AgentRow) -> Vec<&'a AgentRow> {
    let ids = row_forest(rows).reachable_ids(&root.id);
    // Keep the original row order for ties in the existing bulk Resume sort.
    rows.iter().filter(|row| ids.contains(&row.id)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TreeScope {
    Subtree,
    Selected,
}

#[derive(PartialEq, Eq)]
struct ReviewedMember {
    id: AgentId,
    parent: Option<AgentId>,
    name: String,
    shown: String,
    generation: u32,
    skip: Option<&'static str>,
    // Only an eligible Resume target can release held input.
    held: u32,
}

/// The exact registry scope and eligible targets captured by the chord.
#[derive(PartialEq, Eq)]
pub(crate) struct TreeJob {
    scope: TreeScope,
    pub(super) operation: TreeOperation,
    focus: super::Focus,
    pub(super) root: AgentId,
    pub(super) name: String,
    shown_root: String,
    pub(super) size: usize,
    pub(super) targets: Vec<(AgentId, String)>,
    members: Vec<ReviewedMember>,
}

impl TreeJob {
    pub(super) fn label(&self) -> String {
        let name = &self.shown_root;
        match self.scope {
            TreeScope::Subtree => format!("{} at {name}", self.operation.label()),
            TreeScope::Selected => {
                let label = match self.operation {
                    TreeOperation::Unpark => "Wake",
                    TreeOperation::Park => "Park",
                    TreeOperation::Compact => "Compact",
                    _ => unreachable!(),
                };
                format!("{label} {name}")
            }
        }
    }

    pub(super) fn accept_action(&self) -> super::operations::ReviewAccept {
        use super::operations::ReviewAccept::{Enter, Letter};
        match self.operation {
            TreeOperation::Interrupt => Enter("interrupt"),
            TreeOperation::Resume => Letter('r', "resume"),
            _ => unreachable!("routine Tree commands do not open a review"),
        }
    }

    pub(super) fn review_lines(&self) -> Vec<Line<'static>> {
        let mut lines = vec![
            surface::title(&self.label(), theme::ACCENT),
            surface::field("Anchor ID", &self.root.0),
        ];
        lines.push(Line::from(vec![
            Span::styled("Anchor + descendants", theme::ACCENT.bold()),
            Span::styled(" · ", theme::MUTED),
            Span::raw(format!(
                "{} candidate(s), {} skipped",
                self.targets.len(),
                self.size - self.targets.len()
            )),
        ]));
        if self.operation == TreeOperation::Resume {
            let held = self.members.iter().filter(|m| m.held > 0);
            let count = held.clone().count();
            lines.push(Line::styled(
                format!("Resume may release held input on {count} agent(s)."),
                surface::CONSEQUENCE,
            ));
            for member in held.take(3) {
                lines.push(Line::from(vec![
                    surface::literal(&member.shown, theme::OWNER),
                    Span::styled(format!(" · {} held", member.held), surface::CONSEQUENCE),
                ]));
            }
            if count > 3 {
                lines.push(Line::styled(
                    format!("+{} more with held input", count - 3),
                    theme::MUTED,
                ));
            }
            lines.push("No targeted repair. Local drafts stay here.".into());
        } else {
            for (kind, eligible) in [("Apply", true), ("Skip", false)] {
                let items = self.members.iter().filter(|m| m.skip.is_none() == eligible);
                let count = items.clone().count();
                for member in items.take(2) {
                    let reason = member
                        .skip
                        .map_or(String::new(), |skip| format!(" · {skip}"));
                    lines.push(surface::field(kind, &format!("{}{reason}", member.shown)));
                }
                if count > 2 {
                    lines.push(surface::field(kind, &format!("+{} more", count - 2)));
                }
            }
            lines.push(
                "Request interruption of active work, not writer shutdown. Compaction is excluded."
                    .into(),
            );
        }
        lines.push("Daemon rechecks input and writer readiness before applying.".into());
        lines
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
    previous_interrupts: usize,
    previous_queue_issue: bool,
    native_queue_warnings: usize,
    held_queue_warnings: usize,
    changed: Option<String>,
    detail: Vec<String>,
    remaining: HashMap<AgentId, (String, u32)>,
}

impl App {
    pub(super) fn invoke_tree_job(&mut self, job: TreeJob) {
        if job.targets.is_empty() {
            let reason = if job.scope == TreeScope::Selected {
                job.members[0].skip.unwrap_or("ineligible").to_owned()
            } else {
                format!("no candidates ({} skipped)", job.size)
            };
            self.notice(Severity::Info, format!("{}: {reason}", job.label()));
        } else if job.operation == TreeOperation::Interrupt
            || job.members.iter().any(|m| m.held > 0)
        {
            self.open_operation_review(ConfirmationKind::Tree(job));
        } else {
            self.queue_tree(job);
        }
    }

    pub(super) fn tree_job(
        &self,
        operation: TreeOperation,
        scope: TreeScope,
    ) -> Result<TreeJob, &'static str> {
        self.session_snapshot_ready()?;
        if self.tree_run.is_some() {
            return Err("A session batch is already in progress");
        }
        let root = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|row| &row.id == id))
            .ok_or(super::NO_AGENT_SELECTED)?;
        let rows = match scope {
            TreeScope::Subtree => subtree(&self.agents, root),
            TreeScope::Selected => vec![root],
        };
        let mut ids = std::collections::HashSet::new();
        if rows.iter().any(|row| !ids.insert(&row.id))
            || root
                .parent_id
                .as_ref()
                .is_some_and(|parent| ids.contains(parent))
        {
            return Err("Agent tree registration is ambiguous; no action taken");
        }
        let members: Vec<_> = rows
            .iter()
            .map(|row| {
                let skip = self.tree_skip_reason(operation, row);
                ReviewedMember {
                    id: row.id.clone(),
                    parent: row.parent_id.clone(),
                    name: row.name.clone(),
                    shown: self.operation_label(&row.id, 20),
                    generation: self.conversation_generation(&row.id),
                    held: if operation == TreeOperation::Resume && skip.is_none() {
                        row.held
                    } else {
                        0
                    },
                    skip,
                }
            })
            .collect();
        let size = rows.len();
        let named_target = |row: &AgentRow| (row.id.clone(), self.operation_label(&row.id, 24));
        let targets = if operation == TreeOperation::Resume {
            resume_order(rows).map(named_target).collect()
        } else {
            rows.into_iter()
                .filter(|row| self.tree_skip_reason(operation, row).is_none())
                .map(named_target)
                .collect()
        };
        Ok(TreeJob {
            scope,
            operation,
            focus: self.focus,
            root: root.id.clone(),
            name: root.name.clone(),
            shown_root: self.operation_label(&root.id, 24),
            size,
            targets,
            members,
        })
    }

    pub(super) fn tree_skip_reason(
        &self,
        operation: TreeOperation,
        row: &AgentRow,
    ) -> Option<&'static str> {
        if !self.conversation_row_current(&row.id) {
            return Some("conversation refreshing");
        }
        match operation {
            TreeOperation::Resume => {
                return (!row.lifecycle.eligible_for_bulk_resume()).then(|| row.lifecycle.as_str());
            }
            TreeOperation::Park | TreeOperation::Unpark if row.role != Role::Worker => {
                return Some("directors never park");
            }
            TreeOperation::Unpark => {
                return if !matches!(row.lifecycle, Lifecycle::Parked { .. }) {
                    Some("not parked")
                } else {
                    (row.open_requests > 0).then_some("open request")
                };
            }
            _ => {}
        }
        if row.lifecycle != Lifecycle::Running {
            return Some(row.lifecycle.as_str());
        }
        if row.status == RunStatus::Compacting || self.compacting.contains_key(&row.id) {
            return Some("compacting");
        }
        if operation == TreeOperation::Interrupt {
            return (!(row.status.eligible_for_tree_interrupt() || row.open_requests > 0))
                .then_some("no observed active work");
        }
        if row.open_requests > 0 {
            return Some("open request");
        }
        // A live native queue is a barrier. Demi-held input is inert:
        // neither Park nor Compact releases it, and Wake stays promptless.
        if !row.queued.is_empty() {
            return Some("queued input");
        }
        (row.status != RunStatus::Idle).then(|| status_label(row))
    }

    pub(super) fn tree_job_is_current(&self, job: &TreeJob) -> bool {
        self.tree_job(job.operation, job.scope).as_ref() == Ok(job)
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

    pub(super) fn dispatch_tree(&mut self, worker: &Worker, job: TreeJob) {
        self.clear_mutation_progress();
        if !self.drain_feed() || !self.tree_job_is_current(&job) {
            self.notice(
                Severity::Warning,
                format!(
                    "{}: scope or state changed before dispatch; nothing sent",
                    job.label()
                ),
            );
            return;
        }
        let operation = job.operation;
        let key = self.receipt_key();
        if operation == TreeOperation::Compact {
            // Every target's local compaction fence was rechecked above.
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
        let generations: HashMap<_, _> =
            job.members.iter().map(|m| (&m.id, m.generation)).collect();
        let targets = job
            .targets
            .iter()
            .map(|(id, _)| (id.clone(), generations[id]))
            .collect();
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
            previous_interrupts: 0,
            previous_queue_issue: false,
            native_queue_warnings: 0,
            held_queue_warnings: 0,
            changed: None,
            detail: job
                .members
                .iter()
                .filter_map(|member| {
                    member
                        .skip
                        .map(|reason| format!("{} · skipped at selection: {reason}", member.shown))
                })
                .collect(),
            remaining: job
                .targets
                .iter()
                .map(|(id, name)| (id.clone(), (name.clone(), generations[id])))
                .collect(),
        });
        for receipt in worker.spawn_tree(key, operation, targets) {
            self.complete_receipt(receipt);
        }
    }

    pub(super) fn tree_progress(&self) -> Option<String> {
        self.tree_run
            .as_ref()
            .map(|run| format!("{} · {} awaiting receipt", run.label, run.remaining.len()))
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
        let generation = self.conversation_generation(&id);
        let Some(run) = self.tree_run.as_mut().filter(|run| run.key == batch) else {
            return;
        };
        let Some((name, expected)) = run.remaining.remove(&id) else {
            return;
        };
        let mut issue = None;
        let mut queue = None;
        let previous = expected != generation;
        match result {
            Ok(TreeReceipt::InterruptRequested(receipt)) if previous => {
                run.previous_interrupts += 1;
                run.detail.push(format!(
                    "{name} · interrupt requested · conversation changed while awaiting receipt · no draft changed"
                ));
                queue = Some(receipt);
            }
            _ if previous => {
                run.skipped += 1;
                run.detail.push(format!(
                    "{name} · previous conversation receipt not applied"
                ));
                run.changed = Some("conversation changed".into());
            }
            Ok(TreeReceipt::Applied) => {
                run.receipts += 1;
                run.detail.push(format!("{name} · {}", run.applied_label()));
            }
            Ok(TreeReceipt::Queued) => {
                run.queued += 1;
                run.detail.push(format!("{name} · queued for capacity"));
            }
            Ok(TreeReceipt::InterruptRequested(receipt)) => {
                run.receipts += 1;
                run.returned += receipt.cleared.len();
                run.detail.push(format!(
                    "{name} · interrupt requested · {} queued message(s) returned",
                    receipt.cleared.len()
                ));
                run.native_queue_warnings += usize::from(receipt.native_queue_warning.is_some());
                run.held_queue_warnings += usize::from(receipt.held_queue_warning.is_some());
                queue = Some(receipt);
            }
            Ok(TreeReceipt::Skipped(reason)) => {
                run.skipped += 1;
                let reason = safe_inline(&reason);
                run.detail
                    .push(format!("{name} · skipped at apply: {reason}"));
                if run.scope == TreeScope::Selected {
                    run.changed = Some(reason);
                }
            }
            Err(error) => {
                let (title, verb) = match run.scope {
                    TreeScope::Subtree => (format!("{} — {name}", run.label), run.operation.verb()),
                    TreeScope::Selected => (run.label.clone(), run.operation.verb()),
                };
                let origin = RecoveryOrigin::Mutation(verb, id.clone());
                let (state, reason) = match &error {
                    OperationError::NotAttempted(reason) => {
                        run.not_attempted += 1;
                        ("not attempted", reason)
                    }
                    OperationError::Refused(reason) => {
                        run.refused += 1;
                        ("refused", reason)
                    }
                    OperationError::Unconfirmed(reason) => {
                        run.unconfirmed += 1;
                        ("not confirmed", reason)
                    }
                };
                run.detail
                    .push(format!("{name} · {state}: {}", safe_inline(reason)));
                issue = Some((title, origin, error));
            }
        }
        let finished = run.remaining.is_empty();
        if run.operation == TreeOperation::Compact {
            self.release_compaction(&id, CompactionOwner::Tree(batch));
        }
        if let Some(receipt) = queue {
            if previous {
                if self.previous_queue_receipt(&id, "interrupt", receipt)
                    && let Some(run) = &mut self.tree_run
                {
                    run.previous_queue_issue = true;
                }
            } else {
                self.queue_receipt(&id, "interrupt", receipt);
            }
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
        if finished && let Some(mut run) = self.tree_run.take() {
            let failed = run.not_attempted + run.refused + run.unconfirmed;
            // The selected agent's failure already has a complete linked
            // banner. Don't replace it with a second, batch-style receipt.
            if run.scope == TreeScope::Selected && failed != 0 {
                self.dirty = true;
                return;
            }
            let outcome = if run.operation == TreeOperation::Interrupt {
                "requested"
            } else {
                run.applied_label()
            };
            let mut summary = match run.scope {
                TreeScope::Selected if run.receipts == 1 => {
                    let outcome = match run.operation {
                        TreeOperation::Unpark => "started without a prompt",
                        TreeOperation::Park => "writer parked; session kept",
                        TreeOperation::Compact => "compaction confirmed",
                        _ => unreachable!(),
                    };
                    format!("{}: {outcome}", run.label)
                }
                TreeScope::Selected if run.queued == 1 => {
                    format!("{}: queued for capacity", run.label)
                }
                TreeScope::Selected if run.skipped == 1 => format!("{}: skipped", run.label),
                _ => format!(
                    "{}: {} of {} {outcome}, {} skipped",
                    run.label,
                    run.receipts + run.previous_interrupts,
                    run.size,
                    run.skipped
                ),
            };
            if run.previous_interrupts != 0 {
                summary.push_str(&format!(
                    "; conversation changed while awaiting {} receipt(s)",
                    run.previous_interrupts
                ));
                if run.previous_queue_issue {
                    summary.push_str(" · see Issues for queue details");
                }
            }
            if run.queued != 0 && run.scope == TreeScope::Subtree {
                summary.push_str(&format!(", {} queued for capacity", run.queued));
            }
            if run.not_attempted != 0 {
                summary.push_str(&format!(", {} not attempted", run.not_attempted));
            }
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
            if let Some(reason) = run.changed {
                summary.push_str(&format!(": {reason}"));
            }
            let severity = match (
                run.receipts + run.queued,
                failed + run.native_queue_warnings + run.held_queue_warnings,
            ) {
                (_, 0) => Severity::Info,
                (0, _) => Severity::Error,
                _ => Severity::Warning,
            };
            run.detail.sort_unstable();
            if run.unconfirmed > 0 {
                run.detail.push(
                    "Check the affected sessions before trying again. Demi did not retry.".into(),
                );
            }
            self.notice_detail(severity, summary, run.detail.join("\n"));
        }
        self.dirty = true;
    }
}

impl TreeRun {
    fn applied_label(&self) -> &'static str {
        match self.operation {
            TreeOperation::Interrupt => "interrupt requested",
            TreeOperation::Unpark => "started",
            TreeOperation::Park => "parked",
            _ => "confirmed",
        }
    }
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
