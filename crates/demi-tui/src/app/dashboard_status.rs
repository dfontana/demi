//! Keep the owner-wide reducer up to date between paints. A feed drain may
//! include a whole burst; the last frame is enough for the terminal, but the
//! reducer must see each row transition, not only the last painted screen.
use std::io;
use std::time::Instant;

use demi_protocol::agent::{AgentRow, ReportOutcome};

use super::program_status::{CompleteReport, ImportUpdate, ProgramStatusReducer, StatusUpdate};
use super::{App, Link};

/// Carry the exact producer and turn of the verified outcome. The reducer
/// still checks eligibility, freshness and successful settlement.
fn reported_complete(row: &AgentRow) -> Option<CompleteReport> {
    let settled = row.last_settled_turn?;
    (settled.report_outcome == Some(ReportOutcome::Complete)).then(|| CompleteReport {
        agent_id: row.id.clone(),
        turn: settled.turn,
    })
}

#[derive(Default)]
pub(super) struct DashboardStatus {
    reducer: ProgramStatusReducer,
    live: bool,
    pending: Option<StatusUpdate>,
    /// Expiry of the result actually written, not a queued replacement.
    displayed_until: Option<Instant>,
}

impl App {
    pub(super) fn observe_dashboard(&mut self, now: Instant) {
        if !self.dashboard.live || !self.telemetry_current() {
            return;
        }
        let reports = self
            .agents
            .iter()
            .filter_map(reported_complete)
            .collect::<Vec<_>>();
        let import = self.import_status();
        let changed = self.dashboard.reducer.update(
            &self.agents,
            &self.inbox.requests,
            true,
            import,
            &reports,
            now,
        );
        if changed != StatusUpdate::Unchanged {
            self.dashboard.pending = Some(changed);
        }
    }

    pub(super) fn tick_dashboard(&mut self, caught_up: bool, now: Instant) -> io::Result<()> {
        self.write_dashboard(caught_up, now, &mut self.tty.output())
    }

    fn write_dashboard(
        &mut self,
        caught_up: bool,
        now: Instant,
        out: &mut impl io::Write,
    ) -> io::Result<()> {
        if !self.tty.status.supported() {
            return Ok(());
        }
        if self.link.state != Link::Up || !self.link.connected {
            self.dashboard.live = false;
            let changed =
                self.dashboard
                    .reducer
                    .update(&[], &[], false, ImportUpdate::Idle, &[], now);
            if changed != StatusUpdate::Unchanged {
                self.dashboard.pending = Some(changed);
            }
        } else if caught_up && self.authoritative_snapshot_received && self.telemetry_current() {
            // A same-connection registry refresh buffers its row deltas.
            // Hold the last status during that refresh; don't lose a failed
            // member of a still-active burst by seeding a new baseline.
            self.dashboard.live = true;
            self.observe_dashboard(now);
        } else if self
            .dashboard
            .displayed_until
            .is_some_and(|until| now >= until || self.dashboard.pending.is_some())
        {
            self.dashboard.pending = Some(self.dashboard.reducer.clear_stale_display());
        } else {
            return Ok(());
        }
        let Some(update) = self.dashboard.pending.take() else {
            return Ok(());
        };
        let active = matches!(update, StatusUpdate::Set(_));
        self.dashboard.displayed_until = self.dashboard.reducer.result_deadline();
        match update {
            StatusUpdate::Set(frame) | StatusUpdate::Clear(frame) => {
                self.tty.status.update(out, &frame, active)
            }
            StatusUpdate::Unchanged => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Snapshot, test_support::row};
    use demi_protocol::agent::{Role, RunStatus, SettledTurnSummary};
    use demi_protocol::authority::{ProjectAuthority, ProjectHandler};
    use demi_protocol::daemon::Notification;
    use demi_protocol::delivery::TurnStatus::{self, Aborted, Done, Error, Interrupted};
    use demi_protocol::project::{BlockedHandoff, HandoffTarget};

    const WORKING: &[u8] = b"\x1b]7501;state=working:id=demi:app=demi\x1b\\";
    const CLEAR: &[u8] = b"\x1b]7501;state=clear:id=demi\x1b\\";
    const DONE: &[u8] = b"\x1b]7501;state=done:id=demi:app=demi\x1b\\";
    const FAILED: &[u8] = b"\x1b]7501;state=error:id=demi:app=demi\x1b\\";
    const COMPLETE: SettledTurnSummary = summary(2, Done, Some(ReportOutcome::Complete));

    const fn summary(
        turn: u32,
        status: TurnStatus,
        report_outcome: Option<ReportOutcome>,
    ) -> SettledTurnSummary {
        SettledTurnSummary {
            turn,
            status,
            report_outcome,
        }
    }

    // Exercise the real snapshot, row notification, reducer and negotiated
    // status writer. Only the final byte sink is synthetic.
    fn frame(app: &mut App) -> Vec<u8> {
        let mut wire = Vec::new();
        app.write_dashboard(true, Instant::now(), &mut wire)
            .unwrap();
        wire
    }

    fn lead(id: &str) -> AgentRow {
        let mut lead = row(id);
        lead.parent_id = Some("director".into());
        lead.depth = 1;
        lead.lightweight_name_revision = Some(1);
        lead.status = RunStatus::Thinking;
        lead.last_settled_turn = Some(summary(1, Done, None));
        lead
    }

    fn connect(app: &mut App, mut agents: Vec<AgentRow>) {
        let mut director = row("director");
        director.role = Role::Director;
        agents.push(director);
        app.link.state = Link::Up;
        app.link.connected = true;
        app.apply_snapshot(Ok(Snapshot {
            agents,
            ..Snapshot::default()
        }));
    }

    fn start(agents: Vec<AgentRow>) -> App {
        let mut app = App::default();
        let now = Instant::now();
        app.tty.status.query(&mut Vec::new(), now).unwrap();
        app.tty.status.reply(b"7501;?", now);
        connect(&mut app, agents);
        assert_eq!(frame(&mut app), WORKING);
        app
    }

    fn settle(app: &mut App, mut agent: AgentRow, summary: SettledTurnSummary) {
        agent.status = RunStatus::Idle;
        agent.last_settled_turn = Some(summary);
        app.notify(Notification::Row(agent));
    }

    #[test]
    fn only_a_fresh_adjacent_complete_report_emits_done() {
        let mut app = start(vec![lead("a")]);
        settle(&mut app, lead("a"), COMPLETE);
        assert_eq!(frame(&mut app), DONE);
        assert!(frame(&mut app).is_empty());

        for summary in [
            serde_json::from_str(r#"{"turn":2,"status":"done"}"#).unwrap(), // legacy
            summary(2, Done, Some(ReportOutcome::Chat)),
            summary(2, Done, Some(ReportOutcome::Blocked)),
            summary(2, Done, Some(ReportOutcome::Missing)),
            summary(1, Done, Some(ReportOutcome::Complete)), // stale
            summary(3, Done, Some(ReportOutcome::Complete)), // skipped turn
            summary(2, Aborted, Some(ReportOutcome::Complete)),
            summary(2, Interrupted, Some(ReportOutcome::Complete)),
        ] {
            let mut app = start(vec![lead("a")]);
            settle(&mut app, lead("a"), summary);
            assert_eq!(frame(&mut app), CLEAR, "{summary:?}");
        }
    }

    fn blocked(mut lead: AgentRow) -> AgentRow {
        lead.status = RunStatus::Idle;
        lead.last_settled_turn = Some(summary(2, Done, Some(ReportOutcome::Blocked)));
        lead.blocked_handoff = Some(BlockedHandoff {
            target: HandoffTarget {
                authority: ProjectAuthority {
                    lead_id: lead.id.clone(),
                    director_id: lead.parent_id.clone().unwrap(),
                    revision: 1,
                    handler: ProjectHandler::Owner,
                },
                delivery_id: lead.id.0.as_str().into(),
                turn: 2,
            },
            body: "private decision".into(),
            private: true,
            truncated: false,
        });
        lead
    }

    #[test]
    fn owner_handoffs_outrank_work_across_roots_and_dismissal_is_not_done() {
        const BLOCKED: &[u8] = b"\x1b]7501;state=blocked:id=demi:app=demi\x1b\\";
        let mut peer = row("peer");
        peer.role = Role::Director;
        let mut b = lead("b");
        b.parent_id = Some(peer.id.clone());
        let mut app = start(vec![peer.clone(), lead("a"), b.clone()]);
        let mut a = blocked(lead("a"));
        app.notify(Notification::Row(a.clone()));
        assert_eq!(frame(&mut app), BLOCKED, "b is still working");
        let mut b = blocked(b);
        app.notify(Notification::Row(b.clone()));
        a.blocked_handoff = None;
        app.notify(Notification::Row(a.clone()));
        assert!(frame(&mut app).is_empty(), "b still needs input");

        app.link.connected = false;
        assert_eq!(frame(&mut app), CLEAR);
        connect(&mut app, vec![peer, a, b.clone()]);
        assert_eq!(frame(&mut app), BLOCKED);
        app.notify(Notification::Row(lead("c")));
        settle(&mut app, lead("c"), COMPLETE);
        assert!(frame(&mut app).is_empty());
        b.blocked_handoff = None;
        app.notify(Notification::Row(b));
        assert_eq!(frame(&mut app), CLEAR, "no replay of c's hidden finish");
    }

    #[test]
    fn first_turn_requires_both_a_fresh_settlement_and_a_lead() {
        let mut agent = lead("first");
        agent.last_settled_turn = None;
        let first = summary(1, Done, Some(ReportOutcome::Complete));
        let mut app = start(vec![agent.clone()]);
        settle(&mut app, agent.clone(), first);
        assert_eq!(frame(&mut app), DONE);

        let mut app = start(vec![agent.clone()]);
        let mut idle = agent.clone();
        idle.status = RunStatus::Idle;
        app.notify(Notification::Row(idle));
        assert_eq!(frame(&mut app), CLEAR);

        agent.lightweight_name_revision = None; // ordinary direct worker
        let mut app = start(vec![agent.clone()]);
        settle(&mut app, agent, first);
        assert_eq!(frame(&mut app), CLEAR);
    }

    #[test]
    fn reconnect_does_not_replay_a_finish_missed_while_offline() {
        let mut app = start(vec![lead("a")]);
        app.link.connected = false;
        assert_eq!(frame(&mut app), CLEAR);
        let mut missed = lead("a");
        missed.status = RunStatus::Idle;
        missed.last_settled_turn = Some(COMPLETE);
        connect(&mut app, vec![missed.clone()]);
        assert!(frame(&mut app).is_empty());

        // A new episode may start and finish in the very same feed drain.
        missed.status = RunStatus::Thinking;
        app.notify(Notification::Row(missed.clone()));
        let next = serde_json::from_str(r#"{"turn":3,"status":"done","reportOutcome":"complete"}"#)
            .unwrap();
        settle(&mut app, missed, next);
        assert_eq!(frame(&mut app), DONE);
    }

    #[test]
    fn neither_a_nested_worker_nor_another_leads_same_turn_can_supply_the_report() {
        let mut other = lead("other");
        other.status = RunStatus::Idle;
        other.last_settled_turn = Some(COMPLETE);
        let mut nested = lead("child");
        nested.parent_id = Some(other.id.clone());
        nested.depth = 2;
        let mut app = start(vec![other.clone(), nested.clone()]);
        settle(&mut app, nested, COMPLETE);
        assert_eq!(frame(&mut app), CLEAR);

        let mut app = start(vec![other, lead("a")]);
        settle(&mut app, lead("a"), summary(2, Done, None));
        assert_eq!(frame(&mut app), CLEAR);
    }

    #[test]
    fn a_later_complete_report_cannot_hide_a_mixed_burst() {
        for (first, expected) in [
            (COMPLETE, DONE),
            (summary(2, Done, Some(ReportOutcome::Chat)), CLEAR),
            (summary(2, Error, None), FAILED),
        ] {
            let mut app = start(vec![lead("a"), lead("b")]);
            settle(&mut app, lead("a"), first);
            assert!(frame(&mut app).is_empty(), "b is still working");
            settle(&mut app, lead("b"), COMPLETE);
            assert_eq!(frame(&mut app), expected);
        }
    }

    #[test]
    fn stalled_refresh_cannot_extend_or_replay_a_transient_result() {
        for (settled, expected) in [(COMPLETE, DONE), (summary(2, Error, None), FAILED)] {
            let mut app = start(vec![lead("a")]);
            settle(&mut app, lead("a"), settled);
            assert_eq!(frame(&mut app), expected);
            app.link.snapshot_inflight = true;
            let later = Instant::now() + std::time::Duration::from_secs(31);
            let mut wire = Vec::new();
            app.write_dashboard(true, later, &mut wire).unwrap();
            assert_eq!(wire, CLEAR);
            app.link.snapshot_inflight = false;
            app.write_dashboard(true, later, &mut wire).unwrap();
            assert_eq!(wire, CLEAR);
        }
    }

    #[test]
    fn a_backlogged_feed_clears_the_old_result_without_losing_new_work() {
        let mut app = start(vec![lead("a")]);
        settle(&mut app, lead("a"), COMPLETE);
        assert_eq!(frame(&mut app), DONE);
        app.notify(Notification::Row(lead("b")));
        let mut wire = Vec::new();
        app.write_dashboard(false, Instant::now(), &mut wire)
            .unwrap();
        assert_eq!(wire, CLEAR);
        assert_eq!(frame(&mut app), WORKING);
        settle(&mut app, lead("b"), COMPLETE);
        assert_eq!(frame(&mut app), DONE);
    }

    #[test]
    fn same_connection_snapshot_holds_the_current_burst() {
        let mut app = App::default();
        let now = Instant::now();
        app.tty.status.query(&mut Vec::new(), now).unwrap();
        app.tty.status.reply(b"7501;?", now);
        app.link.connected = true;
        app.link.state = Link::Up;
        app.authoritative_snapshot_received = true;
        app.dashboard.live = true;
        app.link.snapshot_inflight = true;
        app.tick_dashboard(true, now).unwrap();
        assert!(app.dashboard.live);
        assert!(app.dashboard.pending.is_none());
    }
}
