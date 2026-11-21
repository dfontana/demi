use super::idle_park::resets_idle_baseline;
use super::ring::Ring;
use crate::shim;
use crate::shim::{Dir, Record, ShimConn, ShimMsg};
use crate::util::now;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Output;
use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::agent::{Lifecycle, RunStatus};
use demi_protocol::attach::{ExitReceipt, LeaseState};
use demi_protocol::daemon::{Notification, SendMode, StopMode};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::ids::{Cursor, Timestamp};
use demi_protocol::meta::{DemiMeta, Origin};
use demi_protocol::transcript::Transcript;
use demi_shim::ShimRequest;
use std::sync::atomic::Ordering;
use tokio::time::Instant;

use super::{
    Actor, PARK_GRACE, PI_EXITED_BEFORE_REPLY, RECONNECT, RECONNECT_RETRY_INTERVAL,
    SHIM_EXIT_GRACE, SHIM_EXIT_POLL_INTERVAL, Stopping, TURN_STATS_EVERY,
};

/// Live records may trigger side actions; replay only rebuilds state.
/// Synthetic launch closes are published without live-record side actions.
#[derive(Clone, Copy)]
enum EmitMode {
    Live,
    Replay,
    SyntheticClose,
}

#[cfg(test)]
#[test]
fn owner_prompt_excerpts_skip_demis_prepended_paragraphs() {
    let resume = crate::daemon::RESUME_MESSAGE
        .replace("{reason}", "its process ended")
        .replace("{time}", "now");
    let note = format!("{} (details).", super::stale::STALE_NOTE_PREFIX);
    assert_eq!(
        owners_words(&format!("{resume}\n\n{note}\n\nfix it\n\nplease")),
        "fix it\n\nplease"
    );
    assert_eq!(owners_words("just mine"), "just mine");
}

#[cfg(test)]
#[path = "emission_tests.rs"]
mod emission_tests;
#[cfg(test)]
#[path = "push_tests.rs"]
mod push_tests;

/// The excerpt of an owner's message that reached the session (a human
/// client's send or steer, DESIGN §5 Push), which marks the run's result
/// owner-prompted. Messages typed inside an attached Pi carry no origin.
fn owner_prompt(event: &AgentEvent) -> Option<String> {
    let AgentEvent::Update(SessionUpdate::UserMessageChunk(chunk)) = event else {
        return None;
    };
    let ContentBlock::Text(text) = &chunk.content else {
        return None;
    };
    (DemiMeta::read(chunk.meta.as_ref()).origin == Some(Origin::Human))
        .then(|| demi_protocol::delivery::owner_prompt_excerpt(owners_words(&text.text)))
}

/// The owner's own text, without the paragraphs Demi prepends to a prompt
/// (the resume message, the stale-workspace note).
fn owners_words(mut text: &str) -> &str {
    let resume = crate::daemon::RESUME_MESSAGE
        .split('{')
        .next()
        .unwrap_or_default();
    while text.starts_with(resume) || text.starts_with(super::stale::STALE_NOTE_PREFIX) {
        match text.split_once("\n\n") {
            Some((_, rest)) => text = rest,
            None => break,
        }
    }
    text
}

impl Actor {
    pub(super) async fn shim_msg(&mut self, m: ShimMsg) {
        match m {
            ShimMsg::Record(r) => self.on_record(r).await,
            ShimMsg::Reply(v) => {
                let tag = self.receipts.pending.pop_front().flatten();
                if let Some(native) = tag {
                    if v["ok"] == false {
                        eprintln!("demid: {}: shim refused: {v}", self.id);
                        if let Some(receipt) = self.receipts.answers.remove(&native) {
                            self.rollback_answer(&receipt.request_id);
                            let _ = receipt.reply.send(Err("shim refused answer write".into()));
                        }
                        if let Some(reply) = self.receipts.delivery.remove(&native) {
                            let _ = reply.send(Err("shim refused delivery write".into()));
                        }
                    } else if let Some(receipt) = self.receipts.answers.remove(&native) {
                        let _ = receipt
                            .reply
                            .send(self.d.reg.finish_request_answer(&receipt.request_id, true));
                    }
                }
            }
            ShimMsg::Exit(v) => self.exited(v).await,
            ShimMsg::Closed => self.lost().await,
        }
    }

    async fn on_record(&mut self, r: Record) {
        let live = r.seq > self.replay_until;
        if live {
            // This actor has crossed its own replay boundary. Capture the
            // preceding root snapshot before this new record mutates it.
            self.notification_restored.store(true, Ordering::Relaxed);
            self.d.push.live_boundary(&self.d, &self.id);
        }
        let Some(codec) = self.codec.as_mut() else {
            return;
        };
        let mut requeue = Vec::new();
        // Receipts are answered once this record's events (a `started`
        // receipt's running status) are persisted and published.
        let mut receipts = Vec::new();
        let events: Vec<AgentEvent> = match r.dir {
            Dir::Out | Dir::Oversized { .. } => {
                let previous_run = codec.run_generation();
                let decoded = match r.dir {
                    Dir::Oversized { bytes } => codec.decode_oversized(&r.body, bytes, r.at),
                    _ => codec.decode(&r.body, r.at),
                };
                let generation = codec.run_generation();
                if live && generation != previous_run {
                    self.d.push.run_started(&self.d, &self.id, generation);
                }
                // Hydration markers come first in their record, as the
                // snapshot is applied before the record's other events.
                let mut markers = Vec::new();
                let mut events = Vec::new();
                for d in decoded {
                    match d {
                        Output::Event(e) => {
                            if let Some(excerpt) = owner_prompt(&e) {
                                self.owner_prompt = Some(excerpt);
                            }
                            events.push(e)
                        }
                        Output::Probed => self.checking_idle = false,
                        Output::TurnEnded => {
                            if live
                                && self
                                    .stats_at
                                    .is_none_or(|at| at.elapsed() >= TURN_STATS_EVERY)
                            {
                                self.want_stats = true;
                            }
                        }
                        o @ (Output::Accepted { .. } | Output::Control { .. }) => receipts.push(o),
                        Output::Settled(settlement) => {
                            // Replay rebuilds the same attribution from the log.
                            let owner_prompt = self.owner_prompt.take();
                            if live {
                                // Persist before advancing the launch cursor. A repeated
                                // record is idempotent by (worker, launch, settle seq).
                                let result = self.record().and_then(|a| {
                                    self.d.reg.settle(
                                        &a,
                                        self.launch,
                                        r.seq,
                                        r.at,
                                        settlement,
                                        owner_prompt,
                                    )
                                });
                                if let Err(e) = result {
                                    // Do not checkpoint past an unpersisted settlement.
                                    eprintln!("demid: {}: {e}", self.id);
                                    self.conn = None;
                                    return;
                                }
                                self.d.push.settled(&self.d, &self.id, self.launch);
                            }
                        }
                        Output::Hydrated(Ok(h)) => {
                            self.attach.awaiting_hydrate = false;
                            markers.push(AgentEvent::Hydrated);
                            for e in h {
                                self.transcript.apply(e.at, &e.update);
                            }
                            self.idle_after_hydrate();
                            if let Some(l) = &mut self.attach.lease
                                && l.status.state == LeaseState::Resuming
                            {
                                l.status.state = LeaseState::Completed;
                                let _ = self.save_attach();
                            }
                            self.d.publish_row(&self.id);
                        }
                        Output::Hydrated(Err(e)) => {
                            self.attach.awaiting_hydrate = false;
                            self.idle_after_hydrate();
                            self.attach_failed(e);
                            self.d.publish_row(&self.id);
                        }
                        Output::QueueCleared { owner, others } => {
                            if !live {
                                continue;
                            }
                            let Some(clearing) = self.receipts.clearing.pop_front() else {
                                continue;
                            };
                            let mut texts = owner;
                            if clearing.requeue {
                                // A dequeue takes back only the owner's messages;
                                // what other agents sent goes straight back in.
                                requeue.extend(others);
                            } else {
                                // An interrupt stops the turn: everything that was
                                // waiting returns to the owner to resend or drop,
                                // labelled so another sender's text isn't taken
                                // for the owner's own.
                                texts.extend(others.into_iter().map(|m| {
                                    if let Some((name, body)) =
                                        demi_protocol::envelope::parse_agent_message(&m.text)
                                    {
                                        return format!("[queued by {name}] {body}");
                                    }
                                    let from = match m.origin {
                                        Some(Origin::Director) => "the director",
                                        _ => "an agent",
                                    };
                                    format!("[queued by {from}] {}", m.text)
                                }));
                            }
                            if let Some(r) = clearing.reply {
                                let _ = r.send(Ok(texts));
                            }
                        }
                    }
                }
                markers.extend(events);
                markers
            }
            Dir::In => codec.decode_input(&r.body, r.at),
            Dir::Tick => {
                self.tick_for = None;
                codec.expire(r.at)
            }
        };
        if self.codec.as_ref().is_some_and(|c| c.is_busy()) {
            self.awaiting_input = false;
        }
        if events.iter().any(resets_idle_baseline) {
            self.idle_since = None;
        }
        let rate_limited = events.iter().any(|event| {
            matches!(
                event,
                AgentEvent::Status {
                    status: RunStatus::RateLimited,
                    ..
                }
            )
        });
        // Extension status/widgets and the queue live on the row; a replay
        // rebuilds them silently.
        let mut live_ui_changed = false;
        for e in &events {
            live_ui_changed |= self.d.reg.apply_live_event(&self.id, e);
        }
        if live && live_ui_changed {
            self.d.publish_row(&self.id);
        }
        for (i, e) in events.into_iter().enumerate() {
            let cursor = Cursor {
                launch: self.launch,
                seq: r.seq,
                idx: i as u32,
            };
            let mode = if live {
                EmitMode::Live
            } else {
                EmitMode::Replay
            };
            self.emit(cursor, r.at, e, mode);
        }
        if live && rate_limited {
            self.begin_rate_limit_stop();
        }
        for receipt in receipts {
            if let Output::Accepted { id, result } = receipt {
                if let Some(reply) = self.receipts.delivery.remove(&id) {
                    let _ = reply.send(result);
                }
            } else if let Output::Control { request_id, result } = receipt {
                self.control_response(request_id, result).await;
            }
        }
        self.last_seq = r.seq;
        self.last_at = Some(r.at);
        if live && let Err(e) = self.d.reg.set_last_seq(&self.id, self.launch, r.seq) {
            eprintln!("demid: {}: {e}", self.id);
        }
        for m in requeue {
            let mode = if m.follow_up {
                SendMode::FollowUp
            } else {
                SendMode::Steer
            };
            let send = HarnessCommand::Send {
                text: m.text,
                mode,
                // The adapter keeps the sender's origin on every one.
                origin: m.origin.unwrap_or(Origin::Agent),
            };
            if let Err(e) = self.write_cmd(send).await {
                eprintln!("demid: {}: requeue after dequeue: {e}", self.id);
            }
        }
        if live {
            self.after_record().await;
        }
    }

    /// Follow-up actions once a live record is in.
    async fn after_record(&mut self) {
        if std::mem::take(&mut self.want_stats) {
            self.stats_at = Some(Instant::now());
            let _ = self.write_cmd(HarnessCommand::GetStats).await;
        }
        let ready = self.ready_for_post_record_actions();
        if ready && std::mem::take(&mut self.want_diffstat) {
            self.snapshot_diffstat().await;
        }
        if ready
            && let Some(s) = self.stopping.as_mut()
            && s.mode == StopMode::Park
            && !s.escalated
        {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    /// The cursor for events that follow the last record's own events.
    fn next_cursor(&self) -> Cursor {
        match self.cursor {
            Some(c) if c.launch == self.launch && c.seq == self.last_seq => Cursor {
                idx: c.idx + 1,
                ..c
            },
            _ => Cursor {
                launch: self.launch,
                seq: self.last_seq,
                idx: 0,
            },
        }
    }

    fn emit(&mut self, cursor: Cursor, at: Timestamp, event: AgentEvent, mode: EmitMode) {
        let live = matches!(mode, EmitMode::Live);
        let publish = !matches!(mode, EmitMode::Replay);
        let reg = &self.d.reg;
        let previous_status = self.status;
        let mut row = false;
        let r = match &event {
            AgentEvent::Update(u) => {
                self.transcript.apply(at, u);
                Ok(())
            }
            AgentEvent::Status { status, .. } => {
                if live && status.is_settled() && self.status != *status {
                    self.want_stats = true;
                    self.want_diffstat = true;
                }
                row = true;
                let r = self.set_run_status(*status);
                // A worker leaving its turn frees its capacity slot (§11).
                if live && previous_status != *status && !status.is_starting_or_mid_turn() {
                    self.d.drain_queue();
                }
                r
            }
            AgentEvent::Usage(u) => {
                row = true;
                reg.set_usage(&self.id, u)
            }
            AgentEvent::InteractionOpen(req) => {
                row = true;
                reg.open_request(req, self.launch)
            }
            AgentEvent::InteractionClose {
                request_id,
                outcome,
            } => {
                row = true;
                reg.close_request(request_id, *outcome)
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("demid: {}: {e}", self.id);
        }
        if live {
            self.d
                .notifications
                .observe(&self.d, &self.id, previous_status, &event);
            self.d.push.observe(&self.d, &self.id, &event);
            // Error notices need no row update; statuses and requests are
            // checked by publish_row below. No per-token tree scans.
            if matches!(&event, AgentEvent::Update(demi_protocol::acp::SessionUpdate::Notice(notice))
                if notice.severity == demi_protocol::acp::NoticeSeverity::Error)
            {
                self.d.push.check(&self.d, std::time::Instant::now());
            }
        }
        self.cursor = Some(cursor);
        let env = EventEnvelope {
            agent_id: self.id.clone(),
            cursor,
            at,
            event,
        };
        if publish {
            self.ring.lock().unwrap().push(env.clone());
            let _ = self.d.bus.send(Notification::Event(env));
        }
        if row {
            if publish {
                self.d.publish_row(&self.id);
            } else {
                self.d.publish_replayed_row(&self.id);
            }
        }
    }

    /// The harness is gone: close what it left open.
    fn finish_launch(&mut self) {
        // Clean exit or lost shim alike: the process's extension UI and
        // queue went with it.
        if self.d.reg.end_live_process(&self.id) {
            self.d.publish_row(&self.id);
        }
        self.receipts.release_on_exit();
        if let Some(mut codec) = self.codec.take() {
            let at = self.last_at.unwrap_or_else(now);
            for e in codec.finish() {
                let cursor = self.next_cursor();
                self.emit(cursor, at, e, EmitMode::SyntheticClose);
            }
        }
    }

    /// Finished launches retain neither transcript data nor replay-ring data;
    /// a subscriber behind the last event replays from the logs.
    fn release_history(&mut self) {
        self.transcript = Transcript::default();
        *self.ring.lock().unwrap() = Ring::starting_after(self.cursor);
    }

    async fn exited(&mut self, info: serde_json::Value) {
        let before = self.status;
        self.finish_launch();
        if let Err(e) = self.d.reg.set_launch_exit(&self.id, self.launch, &info) {
            eprintln!("demid: {}: {e}", self.id);
        }
        if self.req(ShimRequest::AckExit, None).await {
            // The shim exits on the ack. Wait for it to release the session
            // lock, so an immediate resume or send never finds the old writer.
            let dir = self.d.cfg.paths.agent_dir(&self.id);
            let deadline = Instant::now() + SHIM_EXIT_GRACE;
            while shim::alive(&dir) && Instant::now() < deadline {
                tokio::time::sleep(SHIM_EXIT_POLL_INTERVAL).await;
            }
        }
        self.conn = None;
        self.receipts.pending.clear();
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        self.persist_stop(None);
        let _ = self.set_run_status(RunStatus::Idle);
        let stopping = self.stopping.take();
        let receipt = serde_json::from_value::<ExitReceipt>(info).ok();
        let lifecycle = self.conclude(true, stopping.as_ref(), receipt.as_ref(), before);
        for r in stopping.into_iter().flat_map(|s| s.replies) {
            let _ = r.send(Ok(()));
        }
        self.set_lifecycle(lifecycle);
        self.release_history();
        self.snapshot_diffstat().await;
    }

    /// [`conclude_launch`](crate::daemon::conclude_launch) for this launch,
    /// recording the run status (`before`) an interruption cut short.
    fn conclude(
        &mut self,
        exited: bool,
        stopping: Option<&Stopping>,
        exit: Option<&ExitReceipt>,
        before: RunStatus,
    ) -> Lifecycle {
        let dir = self.d.cfg.paths.agent_dir(&self.id);
        let stop = stopping.map(Stopping::terminal_lifecycle);
        let lifecycle = crate::daemon::conclude_launch(&dir, self.launch, exited, stop, exit);
        if matches!(lifecycle, Lifecycle::Interrupted { .. }) {
            let _ = self
                .d
                .reg
                .set_last_status_before_interrupt(&self.id, Some(before));
        }
        lifecycle
    }

    /// The connection dropped without an exit event. A shim that still
    /// holds its lock evicted us for another client: reconnect. A dead shim
    /// means the agent was interrupted.
    async fn lost(&mut self) {
        self.idle_since = None;
        self.conn = None;
        self.receipts.pending.clear();
        self.receipts
            .fail_answers("shim disconnected before answer receipt");
        let agent_dir = self.d.cfg.paths.agent_dir(&self.id);
        let sock = self.d.cfg.paths.shim_sock(&self.id);
        let end = Instant::now() + RECONNECT;
        while shim::alive(&agent_dir) {
            if let Ok(c) = ShimConn::connect_reading(&sock, self.last_seq + 1).await {
                self.conn = Some(c);
                self.receipts.pending.push_back(None);
                return;
            }
            if Instant::now() >= end {
                // Never mark a live harness interrupted: a resume would
                // start a second one on the same session.
                eprintln!("demid: {}: shim alive but unreachable", self.id);
                return;
            }
            tokio::time::sleep(RECONNECT_RETRY_INTERVAL).await;
        }
        // The shim is gone. Take in whatever it logged that we hadn't read.
        let log = agent_dir.join(demi_shim::paths::events_log(self.launch));
        let rest: Vec<Record> =
            tokio::task::block_in_place(|| shim::read_log(&log, self.last_seq)).unwrap_or_default();
        for r in rest {
            self.on_record(r).await;
        }
        // Like reconcile, a receipt that exists means the harness exited,
        // even when it can't be decoded.
        let exit_file = agent_dir.join(demi_shim::paths::exit_json(self.launch));
        let had_exit = exit_file.exists();
        let exit = shim::read_exit(&exit_file);
        if let Some(info) = &exit {
            let _ = self
                .d
                .reg
                .set_launch_exit(&self.id, self.launch, &serde_json::json!(info));
        }
        let before = self.status;
        self.persist_stop(None);
        self.finish_launch();
        let stopping = self.stopping.take();
        let lifecycle = self.conclude(had_exit, stopping.as_ref(), exit.as_ref(), before);
        self.set_lifecycle(lifecycle);
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        for r in stopping.into_iter().flat_map(|s| s.replies) {
            let _ = r.send(Ok(()));
        }
        self.release_history();
    }
}
