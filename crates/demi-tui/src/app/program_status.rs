//! Pure reducer and OSC 7501 encoder for the owner-wide dashboard status.
//!
//! The caller owns terminal capability and output. This module consumes only
//! owner-visible agent rows, open Inbox requests, and verified import/result
//! evidence; it performs no terminal I/O.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use demi_protocol::agent::{AgentRow, Lifecycle, Role, RunStatus, StopReason};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::{AgentId, RequestId};
use demi_protocol::interaction::{InteractionRequest, RequestBody};

const RECORD_ID: &str = "demi";
const APP_ID: &str = "demi";
const RESULT_LIFETIME: Duration = Duration::from_secs(30);
const COPY_MESSAGE_BASE64: &str = "Q29weWluZyBmaWxlcw=="; // "Copying files"

/// An explicit witness from a row's typed `ReportOutcome::Complete`
/// for one exact agent and settled turn.
///
/// The reducer still checks direct-lead identity, exact settled-turn identity,
/// freshness within the observed work episode, and the connection baseline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompleteReport {
    pub agent_id: AgentId,
    pub turn: u32,
}

/// The one import lane observed by the TUI. `Committed`, `Failed`, and
/// `Cancelled` are one-shot events, not durable states to repeat on every tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportUpdate {
    /// No import is currently copying and no new outcome event arrived.
    Idle,
    /// One import batch is copying. A total is usable only when the caller has
    /// verified it; `None` still permits the coarse "Copying files" message.
    Copying {
        copied_bytes: u64,
        verified_total_bytes: Option<NonZeroU64>,
    },
    /// A fresh import event says its batch was committed.
    Committed,
    /// A fresh import event says the batch failed.
    Failed,
    /// A fresh import event says the batch was cancelled or otherwise ended
    /// without a verified outcome.
    Cancelled,
}

/// A changed status frame for the caller to write, or no write when the
/// encoded record is unchanged. `Clear` always targets only Demi's `id=demi`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusUpdate {
    Unchanged,
    Set(Vec<u8>),
    Clear(Vec<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKind {
    Permission,
    Question,
}

impl InputKind {
    const fn wire(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Badge {
    Clear,
    NeedsInput(Option<InputKind>),
    Working {
        copying_files: bool,
        progress: Option<u8>,
    },
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkOutcome {
    Complete,
    Failed,
    Unknown,
}

#[derive(Debug, Default)]
struct Burst {
    /// One baseline turn per currently tracked active episode.
    active_agents: HashMap<AgentId, Option<u32>>,
    import_active: bool,
    saw_complete: bool,
    saw_failure: bool,
    saw_unknown: bool,
}

impl Burst {
    fn is_active(&self) -> bool {
        !self.active_agents.is_empty() || self.import_active
    }

    fn record(&mut self, outcome: WorkOutcome) {
        match outcome {
            WorkOutcome::Complete => self.saw_complete = true,
            WorkOutcome::Failed => self.saw_failure = true,
            WorkOutcome::Unknown => self.saw_unknown = true,
        }
    }
}

/// Tracks one connected terminal path's owner-wide status record.
///
/// Call [`Self::update`] after relevant agent/Inbox feed events, authoritative
/// snapshots, import events, acquisition/release, and periodic ticks. Pass
/// `connected = false` until the current connection has a valid fresh snapshot.
/// The first connected update is used only as a baseline and never replays
/// historical outcomes. A reconnect starts from a new baseline.
#[derive(Debug, Default)]
pub struct ProgramStatusReducer {
    connected: bool,
    has_baseline: bool,
    burst: Option<Burst>,
    result: Option<(Badge, Instant)>,
    open_request_ids: HashSet<RequestId>,
    last_badge: Option<Badge>,
}

impl ProgramStatusReducer {
    /// Reduce the latest owner-visible dashboard state and return an encoded
    /// OSC 7501 frame only when Demi's record changed.
    ///
    /// `complete_reports` is only for exact, explicit `ReportOutcome::Complete`
    /// evidence from the row's settled turn. Do not synthesize it
    /// from `TurnStatus::Done`, idle, a reply, queue state, or missing work.
    pub fn update(
        &mut self,
        agents: &[AgentRow],
        requests: &[InteractionRequest],
        connected: bool,
        import: ImportUpdate,
        complete_reports: &[CompleteReport],
        now: Instant,
    ) -> StatusUpdate {
        if !connected {
            self.reset_connection();
            return self.publish(Badge::Clear);
        }

        if !self.connected || !self.has_baseline {
            self.reset_connection();
            self.connected = true;
            self.has_baseline = true;
            self.seed_snapshot(agents, requests, import);
        } else {
            self.observe_requests(requests);
            self.observe_agents(agents, complete_reports);
            self.observe_import(import);
            self.finish_burst_if_idle(now);
            self.expire_result(now);
        }

        // This owner projection, not a blocked report in history, is the
        // actionable fact. It has no native request kind. Keep tracking work
        // behind it, but never reveal a stale finish on dismissal.
        if agents.iter().any(|row| row.blocked_handoff.is_some()) {
            self.result = None;
            return self.publish(Badge::NeedsInput(None));
        }
        self.publish(self.badge(agents, requests, import, now))
    }

    fn reset_connection(&mut self) {
        self.connected = false;
        self.has_baseline = false;
        self.burst = None;
        self.result = None;
        self.open_request_ids.clear();
    }

    fn seed_snapshot(
        &mut self,
        agents: &[AgentRow],
        requests: &[InteractionRequest],
        import: ImportUpdate,
    ) {
        let active = agents.iter().filter(|row| is_active(row));
        let mut burst = Burst::default();
        for row in active {
            burst
                .active_agents
                .insert(row.id.clone(), settled_turn(row));
        }
        if matches!(import, ImportUpdate::Copying { .. }) {
            burst.import_active = true;
        }
        if burst.is_active() {
            self.burst = Some(burst);
        }
        self.open_request_ids = requests.iter().map(|request| request.id.clone()).collect();
        // Deliberately ignore settled agent outcomes and import terminal events
        // from the acquisition snapshot. They may predate this connection.
    }

    fn observe_requests(&mut self, requests: &[InteractionRequest]) {
        let current: HashSet<RequestId> =
            requests.iter().map(|request| request.id.clone()).collect();
        if current.iter().any(|id| !self.open_request_ids.contains(id)) {
            // A newly arrived owner question supersedes an older short-lived
            // result; a result produced later while blocked remains hidden.
            self.result = None;
        }
        self.open_request_ids = current;
    }

    fn ensure_burst(&mut self) -> &mut Burst {
        self.result = None;
        self.burst.get_or_insert_with(Burst::default)
    }

    fn observe_agents(&mut self, agents: &[AgentRow], complete_reports: &[CompleteReport]) {
        if agents.iter().any(is_active) {
            self.ensure_burst();
        }

        for row in agents {
            let tracked_start = self
                .burst
                .as_ref()
                .and_then(|burst| burst.active_agents.get(&row.id).copied());
            let current_active = is_active(row);
            match (tracked_start, current_active) {
                (None, true) => {
                    self.ensure_burst()
                        .active_agents
                        .insert(row.id.clone(), settled_turn(row));
                }
                (Some(start_turn), true) => {
                    if settled_turn_advanced(start_turn, settled_turn(row)) {
                        if row.status != RunStatus::Retrying {
                            let outcome =
                                agent_episode_outcome(row, agents, start_turn, complete_reports);
                            if let Some(burst) = self.burst.as_mut() {
                                burst.record(outcome);
                            }
                        }
                        // A retry is still active work, not a terminal failure
                        // or a positive result. Rebase this episode on its
                        // latest settled turn and wait for the outer result.
                        if let Some(burst) = self.burst.as_mut() {
                            burst
                                .active_agents
                                .insert(row.id.clone(), settled_turn(row));
                        }
                    }
                }
                (Some(start_turn), false) if is_pre_settlement_error(row, start_turn) => {
                    // `auto_retry_end(success=false)` can expose an Error
                    // before `agent_settled`. Keep the episode alive until its
                    // exact summary or a terminal lifecycle arrives.
                }
                (Some(_), false) if is_waiting_for_input(row) => {
                    // Waiting for an owner answer pauses the episode. Preserve
                    // its turn baseline so it can resume without inventing a
                    // second work item or aging out its exact outcome witness.
                }
                (Some(start_turn), false) => {
                    let outcome = agent_episode_outcome(row, agents, start_turn, complete_reports);
                    if let Some(burst) = self.burst.as_mut() {
                        burst.record(outcome);
                        burst.active_agents.remove(&row.id);
                    }
                }
                (None, false) => {}
            }
        }

        if let Some(burst) = self.burst.as_mut() {
            let present: HashSet<&AgentId> = agents.iter().map(|row| &row.id).collect();
            let missing: Vec<AgentId> = burst
                .active_agents
                .keys()
                .filter(|id| !present.contains(id))
                .cloned()
                .collect();
            for id in missing {
                burst.active_agents.remove(&id);
                burst.record(WorkOutcome::Unknown);
            }
        }
    }

    fn observe_import(&mut self, import: ImportUpdate) {
        match import {
            ImportUpdate::Idle => {
                if let Some(burst) = self.burst.as_mut()
                    && burst.import_active
                {
                    burst.import_active = false;
                    burst.record(WorkOutcome::Unknown);
                }
            }
            ImportUpdate::Copying { .. } => {
                self.ensure_burst().import_active = true;
            }
            ImportUpdate::Committed => {
                self.ensure_burst();
                if let Some(burst) = self.burst.as_mut() {
                    burst.import_active = false;
                    burst.record(WorkOutcome::Complete);
                }
            }
            ImportUpdate::Failed => {
                self.ensure_burst();
                if let Some(burst) = self.burst.as_mut() {
                    burst.import_active = false;
                    burst.record(WorkOutcome::Failed);
                }
            }
            ImportUpdate::Cancelled => {
                self.ensure_burst();
                if let Some(burst) = self.burst.as_mut() {
                    burst.import_active = false;
                    burst.record(WorkOutcome::Unknown);
                }
            }
        }
    }

    fn finish_burst_if_idle(&mut self, now: Instant) {
        let finished = self.burst.as_ref().is_some_and(|burst| !burst.is_active());
        if !finished {
            return;
        }
        let Some(burst) = self.burst.take() else {
            return;
        };
        let result = if burst.saw_failure {
            Some(Badge::Failed)
        } else if burst.saw_complete && !burst.saw_unknown {
            Some(Badge::Done)
        } else {
            None
        };
        self.result = result.and_then(|badge| {
            now.checked_add(RESULT_LIFETIME)
                .map(|expires| (badge, expires))
        });
    }

    fn expire_result(&mut self, now: Instant) {
        if self
            .result
            .as_ref()
            .is_some_and(|(_, expires)| now >= *expires)
        {
            self.result = None;
        }
    }

    fn has_pending_settlement_error(&self, row: &AgentRow) -> bool {
        let Some(start_turn) = self
            .burst
            .as_ref()
            .and_then(|burst| burst.active_agents.get(&row.id))
            .copied()
        else {
            return false;
        };
        is_pre_settlement_error(row, start_turn)
    }

    fn badge(
        &self,
        agents: &[AgentRow],
        requests: &[InteractionRequest],
        import: ImportUpdate,
        now: Instant,
    ) -> Badge {
        if !requests.is_empty() {
            return Badge::NeedsInput(request_kind(requests));
        }

        let active_agent_count = agents
            .iter()
            .filter(|row| is_active(row) || self.has_pending_settlement_error(row))
            .count();
        let import_copying = matches!(import, ImportUpdate::Copying { .. });
        if active_agent_count != 0 || import_copying {
            let copying_files = active_agent_count == 0 && import_copying;
            let progress = match import {
                ImportUpdate::Copying {
                    copied_bytes,
                    verified_total_bytes: Some(total),
                } if copying_files => Some(progress_percent(copied_bytes, total)),
                _ => None,
            };
            return Badge::Working {
                copying_files,
                progress,
            };
        }

        if let Some((badge, expires)) = self.result
            && now < expires
        {
            return badge;
        }
        Badge::Clear
    }

    pub(super) fn result_deadline(&self) -> Option<Instant> {
        self.result
            .filter(|(badge, _)| self.last_badge == Some(*badge))
            .map(|(_, expires)| expires)
    }

    /// The writer still shows an old transient result. Suppress it while
    /// retaining the observed burst for the next authoritative projection.
    pub(super) fn clear_stale_display(&mut self) -> StatusUpdate {
        self.last_badge = None;
        self.publish(Badge::Clear)
    }

    fn publish(&mut self, badge: Badge) -> StatusUpdate {
        if self.last_badge == Some(badge) {
            return StatusUpdate::Unchanged;
        }
        self.last_badge = Some(badge);
        let bytes = encode_status(badge);
        match badge {
            Badge::Clear => StatusUpdate::Clear(bytes),
            _ => StatusUpdate::Set(bytes),
        }
    }
}

fn settled_turn(row: &AgentRow) -> Option<u32> {
    row.last_settled_turn.map(|turn| turn.turn)
}

fn settled_turn_advanced(start: Option<u32>, current: Option<u32>) -> bool {
    match (start, current) {
        (Some(start), Some(current)) => current > start,
        (None, Some(current)) => current > 0,
        _ => false,
    }
}

fn is_active(row: &AgentRow) -> bool {
    if matches!(&row.lifecycle, Lifecycle::Starting) {
        return true;
    }
    matches!(&row.lifecycle, Lifecycle::Running | Lifecycle::Attached)
        && matches!(
            row.status,
            RunStatus::Starting
                | RunStatus::Thinking
                | RunStatus::Tool
                | RunStatus::Compacting
                | RunStatus::Retrying
        )
}

fn is_waiting_for_input(row: &AgentRow) -> bool {
    matches!(&row.lifecycle, Lifecycle::Running | Lifecycle::Attached)
        && row.status == RunStatus::WaitingInput
}

fn is_pre_settlement_error(row: &AgentRow, start_turn: Option<u32>) -> bool {
    matches!(&row.lifecycle, Lifecycle::Running)
        && row.status == RunStatus::Error
        && !settled_turn_advanced(start_turn, settled_turn(row))
}

fn is_direct_lead(row: &AgentRow, agents: &[AgentRow]) -> bool {
    row.role == Role::Worker
        && row.parent_id.as_ref().is_some_and(|parent_id| {
            agents
                .iter()
                .any(|candidate| &candidate.id == parent_id && candidate.role == Role::Director)
        })
        && (row.project_authority.is_some() || row.lightweight_name_revision.is_some())
}

fn is_fresh_complete_direct_lead_turn(
    row: &AgentRow,
    agents: &[AgentRow],
    start_turn: Option<u32>,
    complete_reports: &[CompleteReport],
) -> bool {
    let Some(settled) = row.last_settled_turn else {
        return false;
    };
    let adjacent = match start_turn {
        Some(start) => start.checked_add(1) == Some(settled.turn),
        None => settled.turn == 1,
    };
    adjacent
        && settled.status == TurnStatus::Done
        && matches!(&row.lifecycle, Lifecycle::Running)
        && is_direct_lead(row, agents)
        && complete_reports
            .iter()
            .any(|report| report.agent_id == row.id && report.turn == settled.turn)
}

fn agent_episode_outcome(
    row: &AgentRow,
    agents: &[AgentRow],
    start_turn: Option<u32>,
    complete_reports: &[CompleteReport],
) -> WorkOutcome {
    if matches!(&row.lifecycle, Lifecycle::Failed { .. })
        || matches!(
            &row.lifecycle,
            Lifecycle::Stopped(StopReason::RateLimited { .. })
        )
    {
        return WorkOutcome::Failed;
    }

    if settled_turn_advanced(start_turn, settled_turn(row)) {
        if row
            .last_settled_turn
            .is_some_and(|turn| matches!(turn.status, TurnStatus::Error | TurnStatus::RateLimited))
        {
            return WorkOutcome::Failed;
        }
        if is_fresh_complete_direct_lead_turn(row, agents, start_turn, complete_reports) {
            return WorkOutcome::Complete;
        }
    }
    WorkOutcome::Unknown
}

fn request_kind(requests: &[InteractionRequest]) -> Option<InputKind> {
    let mut kind = None;
    for request in requests {
        let request_kind = match &request.body {
            RequestBody::Permission(_) => InputKind::Permission,
            RequestBody::Elicitation(_) => InputKind::Question,
        };
        match kind {
            Some(existing) if existing != request_kind => return None,
            None => kind = Some(request_kind),
            _ => {}
        }
    }
    kind
}

fn progress_percent(copied_bytes: u64, verified_total_bytes: NonZeroU64) -> u8 {
    let total = u128::from(verified_total_bytes.get());
    let copied = u128::from(copied_bytes).min(total);
    ((copied * 100) / total) as u8
}

fn encode_status(badge: Badge) -> Vec<u8> {
    let mut frame = Vec::with_capacity(128);
    frame.extend_from_slice(b"\x1b]7501;state=");
    match badge {
        Badge::Clear => {
            frame.extend_from_slice(b"clear:id=");
            frame.extend_from_slice(RECORD_ID.as_bytes());
        }
        Badge::NeedsInput(kind) => {
            frame.extend_from_slice(b"blocked:id=");
            frame.extend_from_slice(RECORD_ID.as_bytes());
            frame.extend_from_slice(b":app=");
            frame.extend_from_slice(APP_ID.as_bytes());
            if let Some(kind) = kind {
                frame.extend_from_slice(b":kind=");
                frame.extend_from_slice(kind.wire().as_bytes());
            }
        }
        Badge::Working {
            copying_files,
            progress,
        } => {
            frame.extend_from_slice(b"working:id=");
            frame.extend_from_slice(RECORD_ID.as_bytes());
            frame.extend_from_slice(b":app=");
            frame.extend_from_slice(APP_ID.as_bytes());
            if let Some(progress) = progress {
                frame.extend_from_slice(b":progress=");
                frame.extend_from_slice(progress.to_string().as_bytes());
            }
            if copying_files {
                frame.extend_from_slice(b":msg=");
                frame.extend_from_slice(COPY_MESSAGE_BASE64.as_bytes());
            }
        }
        Badge::Done => {
            frame.extend_from_slice(b"done:id=");
            frame.extend_from_slice(RECORD_ID.as_bytes());
            frame.extend_from_slice(b":app=");
            frame.extend_from_slice(APP_ID.as_bytes());
        }
        Badge::Failed => {
            frame.extend_from_slice(b"error:id=");
            frame.extend_from_slice(RECORD_ID.as_bytes());
            frame.extend_from_slice(b":app=");
            frame.extend_from_slice(APP_ID.as_bytes());
        }
    }
    frame.extend_from_slice(b"\x1b\\");
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use demi_protocol::agent::SettledTurnSummary;
    use serde_json::json;

    fn row(id: &str, parent: Option<&str>, role: &str) -> AgentRow {
        serde_json::from_value(json!({
            "id": id,
            "name": id,
            "role": role,
            "parentId": parent,
            "depth": if parent.is_some() { 1 } else { 0 },
            "harness": "pi",
            "cwd": "/tmp",
            "lifecycle": { "state": "running" },
            "status": "idle",
            "openRequests": 0,
        }))
        .unwrap()
    }

    fn director() -> AgentRow {
        row("director", None, "director")
    }

    fn direct_lead(id: &str) -> AgentRow {
        let mut lead = row(id, Some("director"), "worker");
        lead.lightweight_name_revision = Some(1);
        lead
    }

    fn active(row: &mut AgentRow, turn: Option<u32>) {
        row.lifecycle = Lifecycle::Running;
        row.status = RunStatus::Thinking;
        row.last_settled_turn = turn.map(|turn| SettledTurnSummary {
            turn,
            status: TurnStatus::Done,
            report_outcome: None,
        });
    }

    fn settled(row: &mut AgentRow, turn: u32, status: TurnStatus) {
        row.lifecycle = Lifecycle::Running;
        row.status = RunStatus::Idle;
        row.last_settled_turn = Some(SettledTurnSummary {
            turn,
            status,
            report_outcome: None,
        });
    }

    fn report(row: &AgentRow, turn: u32) -> CompleteReport {
        CompleteReport {
            agent_id: row.id.clone(),
            turn,
        }
    }

    fn question(id: &str, agent: &str) -> InteractionRequest {
        serde_json::from_value(json!({
            "id": id,
            "agentId": agent,
            "createdAt": 1,
            "nativeId": id,
            "body": {
                "kind": "elicitation",
                "request": {
                    "mode": "form",
                    "sessionId": "session",
                    "message": "Question",
                    "requestedSchema": {
                        "type": "object",
                        "properties": { "answer": { "type": "string" } }
                    }
                }
            }
        }))
        .unwrap()
    }

    fn frame(update: StatusUpdate) -> String {
        let bytes = match update {
            StatusUpdate::Set(bytes) | StatusUpdate::Clear(bytes) => bytes,
            StatusUpdate::Unchanged => panic!("expected a changed status frame"),
        };
        String::from_utf8(bytes).unwrap()
    }

    fn assert_working_or_unchanged(update: StatusUpdate) {
        match update {
            StatusUpdate::Set(bytes) => {
                assert!(String::from_utf8(bytes).unwrap().contains("state=working"));
            }
            StatusUpdate::Unchanged => {}
            StatusUpdate::Clear(_) => panic!("ongoing work must not clear its status"),
        }
    }

    fn baseline(reducer: &mut ProgramStatusReducer, agents: &[AgentRow], now: Instant) {
        let _ = reducer.update(agents, &[], true, ImportUpdate::Idle, &[], now);
    }

    #[test]
    fn encoder_uses_scoped_record_st_and_coarse_status_fields() {
        assert_eq!(
            String::from_utf8(encode_status(Badge::Clear)).unwrap(),
            "\x1b]7501;state=clear:id=demi\x1b\\"
        );
        assert_eq!(
            String::from_utf8(encode_status(Badge::NeedsInput(Some(
                InputKind::Permission
            ))))
            .unwrap(),
            "\x1b]7501;state=blocked:id=demi:app=demi:kind=permission\x1b\\"
        );
        assert_eq!(
            String::from_utf8(encode_status(Badge::Working {
                copying_files: true,
                progress: Some(50),
            }))
            .unwrap(),
            "\x1b]7501;state=working:id=demi:app=demi:progress=50:msg=Q29weWluZyBmaWxlcw==\x1b\\"
        );
        assert_eq!(
            String::from_utf8(encode_status(Badge::Done)).unwrap(),
            "\x1b]7501;state=done:id=demi:app=demi\x1b\\"
        );
        assert_eq!(
            String::from_utf8(encode_status(Badge::Failed)).unwrap(),
            "\x1b]7501;state=error:id=demi:app=demi\x1b\\"
        );
    }

    #[test]
    fn fresh_exact_complete_direct_lead_turn_can_show_done() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(1));
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        settled(&mut lead, 2, TurnStatus::Done);
        let update = reducer.update(
            &[director, lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[report(&lead, 2)],
            now + Duration::from_secs(1),
        );
        assert!(frame(update).contains("state=done"));
    }

    #[test]
    fn completion_witness_must_match_the_fresh_row_and_exact_turn() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(1));
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        settled(&mut lead, 2, TurnStatus::Done);
        let mismatched = [
            CompleteReport {
                agent_id: lead.id.clone(),
                turn: 3,
            },
            CompleteReport {
                agent_id: AgentId::from("another-lead"),
                turn: 2,
            },
        ];
        let update = reducer.update(
            &[director, lead],
            &[],
            true,
            ImportUpdate::Idle,
            &mismatched,
            now + Duration::from_secs(1),
        );
        assert!(matches!(
            update,
            StatusUpdate::Clear(_) | StatusUpdate::Unchanged
        ));
    }

    #[test]
    fn only_a_marked_direct_project_lead_can_complete_the_burst() {
        for (worker_id, parent_id) in [("child", "lead"), ("ordinary-worker", "director")] {
            let now = Instant::now();
            let mut reducer = ProgramStatusReducer::default();
            let director = director();
            let lead = direct_lead("lead");
            let mut worker = row(worker_id, Some(parent_id), "worker");
            active(&mut worker, Some(1));
            baseline(
                &mut reducer,
                &[director.clone(), lead.clone(), worker.clone()],
                now,
            );

            settled(&mut worker, 2, TurnStatus::Done);
            let update = reducer.update(
                &[director, lead, worker.clone()],
                &[],
                true,
                ImportUpdate::Idle,
                &[report(&worker, 2)],
                now + Duration::from_secs(1),
            );
            assert!(matches!(
                update,
                StatusUpdate::Clear(_) | StatusUpdate::Unchanged
            ));
        }
    }

    #[test]
    fn initial_and_reconnected_snapshots_do_not_replay_stale_completion() {
        let now = Instant::now();
        let director = director();
        let mut lead = direct_lead("lead");
        settled(&mut lead, 4, TurnStatus::Done);
        let agents = [director, lead.clone()];
        let stale_witness = [report(&lead, 4)];
        let mut reducer = ProgramStatusReducer::default();

        let initial = reducer.update(&agents, &[], true, ImportUpdate::Idle, &stale_witness, now);
        assert!(matches!(
            initial,
            StatusUpdate::Clear(_) | StatusUpdate::Unchanged
        ));

        let _ = reducer.update(
            &[],
            &[],
            false,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        let reconnected = reducer.update(
            &agents,
            &[],
            true,
            ImportUpdate::Idle,
            &stale_witness,
            now + Duration::from_secs(2),
        );
        assert!(matches!(
            reconnected,
            StatusUpdate::Clear(_) | StatusUpdate::Unchanged
        ));
    }

    #[test]
    fn normal_chat_turn_without_complete_report_clears_instead_of_done() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(1));
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        settled(&mut lead, 2, TurnStatus::Done);
        let update = reducer.update(
            &[director, lead],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        assert!(matches!(
            update,
            StatusUpdate::Clear(_) | StatusUpdate::Unchanged
        ));
    }

    #[test]
    fn missing_or_aborted_results_never_become_positive() {
        for (status, lifecycle) in [
            (TurnStatus::Aborted, Lifecycle::Running),
            (TurnStatus::Interrupted, Lifecycle::Running),
            (TurnStatus::Done, Lifecycle::Interrupted { reason: None }),
            (TurnStatus::Done, Lifecycle::Parked { auto: None }),
            (TurnStatus::Done, Lifecycle::Attached),
            (TurnStatus::Done, Lifecycle::Stopped(StopReason::User)),
        ] {
            let now = Instant::now();
            let mut reducer = ProgramStatusReducer::default();
            let director = director();
            let mut lead = direct_lead("lead");
            active(&mut lead, Some(1));
            baseline(&mut reducer, &[director.clone(), lead.clone()], now);

            lead.lifecycle = lifecycle;
            lead.status = RunStatus::Idle;
            lead.last_settled_turn = Some(SettledTurnSummary {
                turn: 2,
                status,
                report_outcome: None,
            });
            let update = reducer.update(
                &[director, lead.clone()],
                &[],
                true,
                ImportUpdate::Idle,
                &[report(&lead, 2)],
                now + Duration::from_secs(1),
            );
            assert!(matches!(
                update,
                StatusUpdate::Clear(_) | StatusUpdate::Unchanged
            ));
        }
    }

    #[test]
    fn a_waiting_input_row_keeps_its_turn_baseline_until_it_resumes() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(1));
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        lead.status = RunStatus::WaitingInput;
        let request = question("q1", "lead");
        let blocked = reducer.update(
            &[director.clone(), lead.clone()],
            std::slice::from_ref(&request),
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        assert!(frame(blocked).contains("state=blocked"));
        assert!(
            reducer
                .update(
                    &[director.clone(), lead.clone()],
                    std::slice::from_ref(&request),
                    true,
                    ImportUpdate::Idle,
                    &[],
                    now + Duration::from_secs(2),
                )
                .eq(&StatusUpdate::Unchanged)
        );

        settled(&mut lead, 2, TurnStatus::Done);
        let done = reducer.update(
            &[director, lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[report(&lead, 2)],
            now + Duration::from_secs(3),
        );
        assert!(frame(done).contains("state=done"));
    }

    #[test]
    fn failure_earlier_in_an_overlapping_burst_wins_over_later_success() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut failed_lead = direct_lead("failed-lead");
        let mut successful_lead = direct_lead("successful-lead");
        active(&mut failed_lead, Some(1));
        active(&mut successful_lead, Some(1));
        baseline(
            &mut reducer,
            &[
                director.clone(),
                failed_lead.clone(),
                successful_lead.clone(),
            ],
            now,
        );

        settled(&mut failed_lead, 2, TurnStatus::Error);
        let still_working = reducer.update(
            &[
                director.clone(),
                failed_lead.clone(),
                successful_lead.clone(),
            ],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        assert_working_or_unchanged(still_working);

        settled(&mut successful_lead, 2, TurnStatus::Done);
        let failed = reducer.update(
            &[director, failed_lead, successful_lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[report(&successful_lead, 2)],
            now + Duration::from_secs(2),
        );
        assert!(frame(failed).contains("state=error"));
    }

    #[test]
    fn new_owner_question_clears_a_prior_result_instead_of_revealing_it_later() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(1));
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);
        settled(&mut lead, 2, TurnStatus::Done);
        let done = reducer.update(
            &[director.clone(), lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[report(&lead, 2)],
            now + Duration::from_secs(1),
        );
        assert!(frame(done).contains("state=done"));

        let blocked = reducer.update(
            &[director.clone(), lead.clone()],
            &[question("q2", "lead")],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(2),
        );
        assert!(frame(blocked).contains("state=blocked"));
        let clear = reducer.update(
            &[director, lead],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(3),
        );
        assert!(frame(clear).contains("state=clear"));
    }

    #[test]
    fn import_progress_is_only_reported_when_it_is_the_sole_activity() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        let total = NonZeroU64::new(10).unwrap();

        let copying = reducer.update(
            std::slice::from_ref(&director),
            &[],
            true,
            ImportUpdate::Copying {
                copied_bytes: 5,
                verified_total_bytes: Some(total),
            },
            &[],
            now,
        );
        assert!(frame(copying).contains(":progress=50:msg="));

        active(&mut lead, None);
        let mixed = reducer.update(
            &[director.clone(), lead],
            &[],
            true,
            ImportUpdate::Copying {
                copied_bytes: 5,
                verified_total_bytes: Some(total),
            },
            &[],
            now + Duration::from_secs(1),
        );
        let mixed = frame(mixed);
        assert!(mixed.contains("state=working"));
        assert!(!mixed.contains("progress="));
        assert!(!mixed.contains("msg="));
    }

    #[test]
    fn committed_import_is_positive_and_expiry_clears_the_record() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        baseline(&mut reducer, std::slice::from_ref(&director), now);

        let done = reducer.update(
            std::slice::from_ref(&director),
            &[],
            true,
            ImportUpdate::Committed,
            &[],
            now + Duration::from_secs(1),
        );
        assert!(frame(done).contains("state=done"));
        let expired = reducer.update(
            &[director],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(31),
        );
        assert!(frame(expired).contains("state=clear"));
    }

    #[test]
    fn absent_settlement_is_unknown_not_a_success_by_elimination() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, None);
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        lead.lifecycle = Lifecycle::Running;
        lead.status = RunStatus::Idle;
        lead.last_settled_turn = None;
        let update = reducer.update(
            &[director, lead],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        assert!(matches!(
            update,
            StatusUpdate::Clear(_) | StatusUpdate::Unchanged
        ));
    }

    #[test]
    fn retry_end_error_waits_for_the_exact_settlement_before_failing() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(7));
        lead.status = RunStatus::Retrying;
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        // `auto_retry_end(success=false)` updates run status before the outer
        // `agent_settled` summary; turn 7 is still the only settled turn.
        lead.status = RunStatus::Error;
        let pending = reducer.update(
            &[director.clone(), lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        assert_working_or_unchanged(pending);

        settled(&mut lead, 8, TurnStatus::Error);
        let failed = reducer.update(
            &[director, lead],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(2),
        );
        assert!(frame(failed).contains("state=error"));
    }

    #[test]
    fn retry_end_error_followed_by_aborted_settlement_clears() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(7));
        lead.status = RunStatus::Retrying;
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        lead.status = RunStatus::Error;
        let pending = reducer.update(
            &[director.clone(), lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        assert_working_or_unchanged(pending);

        settled(&mut lead, 8, TurnStatus::Aborted);
        let clear = reducer.update(
            &[director, lead],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(2),
        );
        assert!(frame(clear).contains("state=clear"));
    }

    #[test]
    fn retrying_remains_work_and_does_not_record_an_intermediate_failure() {
        let now = Instant::now();
        let mut reducer = ProgramStatusReducer::default();
        let director = director();
        let mut lead = direct_lead("lead");
        active(&mut lead, Some(1));
        baseline(&mut reducer, &[director.clone(), lead.clone()], now);

        lead.lifecycle = Lifecycle::Running;
        lead.status = RunStatus::Retrying;
        lead.last_settled_turn = Some(SettledTurnSummary {
            turn: 2,
            status: TurnStatus::Error,
            report_outcome: None,
        });
        let retrying = reducer.update(
            &[director.clone(), lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[],
            now + Duration::from_secs(1),
        );
        assert_working_or_unchanged(retrying);

        settled(&mut lead, 3, TurnStatus::Done);
        let completed = reducer.update(
            &[director, lead.clone()],
            &[],
            true,
            ImportUpdate::Idle,
            &[report(&lead, 3)],
            now + Duration::from_secs(2),
        );
        assert!(frame(completed).contains("state=done"));
    }
}
