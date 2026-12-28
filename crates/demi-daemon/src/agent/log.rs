use super::idle_park::resets_idle_baseline;
use super::ring::Ring;
use super::stdio::InputError;
use crate::journal::{Dir, Record};
use crate::paths::{exit_json, stderr_log};
use crate::record::{self, Decoded, Display, Observed, Step};
use crate::util::now;
use crate::writer::{self, Proof};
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
use std::os::unix::process::ExitStatusExt;
use std::sync::atomic::Ordering;
use tokio::time::Instant;

use super::{
    Actor, PARK_GRACE, PI_EXITED_BEFORE_REPLY, PipeEvent, Result, TURN_STATS_EVERY, WriteTag,
};

// Historical session text can still contain the retired recovery paragraph.
const OLD_STALE_NOTE: &str = "[Demi] Your workspace was stale";

#[cfg(test)]
#[test]
fn owner_prompt_excerpts_skip_demis_prepended_paragraphs() {
    let resume = crate::daemon::RESUME_MESSAGE
        .replace("{reason}", "its process ended")
        .replace("{time}", "now");
    let note = format!("{OLD_STALE_NOTE} (details).");
    assert_eq!(
        owners_words(&format!("{resume}\n\n{note}\n\nfix it\n\nplease")),
        "fix it\n\nplease"
    );
    assert_eq!(owners_words("just mine"), "just mine");
}

#[cfg(test)]
#[tokio::test]
async fn external_review_does_not_set_or_replace_settled_owner_attribution() {
    use crate::agent::connected_actor::ConnectedActor;
    use crate::daemon::test_support::FakeDriver;
    use demi_adapters::driver::Settlement;
    use demi_protocol::delivery::TurnStatus;
    use demi_protocol::envelope::format_external_review;
    use serde_json::json;

    let mut w = ConnectedActor::new("review-provenance");
    let review = format_external_review("report", 1, "{}");
    let resume = crate::daemon::RESUME_MESSAGE
        .replace("{reason}", "its process ended")
        .replace("{time}", "now");
    let wrapped = format!("{resume}\n\n{OLD_STALE_NOTE} (details).\n\n{review}");
    let quote = format!("I am quoting a note below:\n{review}");
    for (inputs, expected) in [
        (vec![review.as_str()], None),
        (vec![wrapped.as_str()], None),
        (
            vec!["ordinary owner input", review.as_str()],
            Some("ordinary owner input".into()),
        ),
        (
            vec![quote.as_str()],
            Some(demi_protocol::delivery::owner_prompt_excerpt(&quote)),
        ),
    ] {
        let mut outputs: Vec<_> = inputs
            .into_iter()
            .map(|text| {
                Output::Event(AgentEvent::Update(
                    serde_json::from_value(json!({
                        "sessionUpdate":"user_message_chunk",
                        "content":{"type":"text","text":text},
                        "_meta":{"demi":{"origin":"human"}},
                    }))
                    .unwrap(),
                ))
            })
            .collect();
        outputs.push(Output::Settled(Settlement {
            report: None,
            source_message_id: None,
            status: TurnStatus::Done,
            text: "reviewed".into(),
            error: None,
            usage: None,
        }));
        w.actor.codec = Some(Box::new(FakeDriver {
            outputs,
            ..FakeDriver::default()
        }));
        w.actor
            .record_frame(Dir::Out, b"normalized settlement".to_vec())
            .await;
        let result = w.actor.d.reg.result(&w.actor.id, false).unwrap().unwrap();
        assert_eq!(result.owner_prompt, expected);
    }
}

#[cfg(test)]
#[path = "emission_tests.rs"]
mod emission_tests;
#[cfg(test)]
#[path = "push_tests.rs"]
mod push_tests;

/// The excerpt of an owner's message that reached the session (a human
/// client's send or steer), which marks the run's result
/// owner-prompted. Messages typed inside an attached Pi carry no origin.
fn owner_prompt(event: &AgentEvent) -> Option<String> {
    let AgentEvent::Update(SessionUpdate::UserMessageChunk(chunk)) = event else {
        return None;
    };
    let ContentBlock::Text(text) = &chunk.content else {
        return None;
    };
    let words = owners_words(&text.text);
    // Artifact feedback shares the durable inbound lane. The exact current
    // or legacy header can suppress positive owner attribution, never prove
    // a sender or authorize an operation.
    let meta = DemiMeta::read(chunk.meta.as_ref());
    if meta.origin != Some(Origin::Human)
        || demi_protocol::envelope::has_external_review_header(words)
    {
        return None;
    }
    if let Some(excerpt) = meta.attachment_prompt_excerpt {
        // This is already bounded and flattened from the original draft by
        // the adapter, not extracted from the recipient's projected body.
        return Some(excerpt);
    }
    Some(demi_protocol::delivery::owner_prompt_excerpt(words))
}

/// The owner's own text, without the paragraphs Demi prepends to a prompt
/// (the resume message, the stale-workspace note).
fn owners_words(mut text: &str) -> &str {
    let resume = crate::daemon::RESUME_MESSAGE
        .split('{')
        .next()
        .unwrap_or_default();
    while text.starts_with(resume) || text.starts_with(OLD_STALE_NOTE) {
        match text.split_once("\n\n") {
            Some((_, rest)) => text = rest,
            None => break,
        }
    }
    text
}

impl Actor {
    pub(super) async fn pipe_event(&mut self, event: PipeEvent) {
        match event {
            PipeEvent::Output(Ok(Some((dir, body)))) => self.record_frame(dir, body).await,
            PipeEvent::Output(Ok(None)) | PipeEvent::Stderr(Ok(_)) | PipeEvent::DrainTimeout => {}
            PipeEvent::Output(Err(error)) => self.fail_transport(format!("read stdout: {error}")),
            PipeEvent::Stderr(Err(error)) => eprintln!("demid: {}: read stderr: {error}", self.id),
            PipeEvent::Write(result, tag) => {
                let result = result.map_err(|e| format!("harness stdin write: {e}"));
                if let Some(tag) = tag {
                    self.write_receipt(tag, result.clone());
                }
                if let Err(error) = result {
                    // A harness exiting as stdin writes race its close is
                    // ordinary. Await its reaped result, not a synthetic exit.
                    self.abort_input(&error);
                    self.stop_writer();
                }
            }
            PipeEvent::Reaped(status) => {
                let conn = self.conn.as_mut().unwrap();
                match status {
                    Ok(status) => conn.reaped = Some(status),
                    Err(error) => {
                        conn.wait_failed = true;
                        self.fail_transport(format!("wait for writer guard: {error}"));
                    }
                }
                self.stop_writer();
                self.abort_input(PI_EXITED_BEFORE_REPLY);
            }
        }
        if self
            .conn
            .as_ref()
            .is_some_and(|c| (c.reaped.is_some() || c.wait_failed) && c.drains_done())
        {
            self.finish_process().await;
        }
    }

    pub(super) fn abort_input(&mut self, error: &str) {
        let aborted = self.conn.as_mut().map(super::Stdio::abort_input);
        // The actor tracks the ordered opening input independently of
        // catalogue queries and receipts, only up to real prompt journaling.
        self.hold_opening_input();
        if let Some((pipe, staged)) = aborted {
            self.fail_write_receipts(pipe, error);
            self.fail_write_receipts(staged, InputError::Closed.message());
        }
    }

    pub(super) fn fail_write_receipts(&mut self, tags: Vec<WriteTag>, error: &str) {
        for tag in tags {
            self.write_receipt(tag, Err(error.into()));
        }
    }

    pub(super) fn fail_transport(&mut self, error: String) {
        if self.transport_error.is_none() {
            eprintln!("demid: {}: {error}", self.id);
            self.abort_input(&error);
            self.stop_writer();
            self.transport_error = Some(error);
        }
    }

    /// Route both direct refusal and pipe completion through the same tag.
    /// Only an answer commits on write. A successful prompt/control write
    /// keeps its caller pending for the matching harness receipt.
    pub(super) fn write_receipt(&mut self, tag: WriteTag, result: Result<()>) {
        match tag {
            WriteTag::Answer(native) => {
                if let Some(receipt) = self.receipts.answers.remove(&native) {
                    let result = match result {
                        Ok(()) => self
                            .d
                            .reg
                            .finish_request_answer_with_outcome(
                                &receipt.request_id,
                                true,
                                receipt.outcome.as_ref(),
                            )
                            .inspect(|()| self.d.publish_row(&self.id)),
                        Err(error) => {
                            self.rollback_answer(&receipt.request_id);
                            Err(error)
                        }
                    };
                    let _ = receipt.reply.send(result);
                }
            }
            WriteTag::Delivery(id) => {
                if let Err(error) = result
                    && let Some(receipt) = self.receipts.delivery.remove(&id)
                {
                    let _ = receipt.reply.send(Err(error));
                }
            }
            WriteTag::Control(id) => {
                if let Err(error) = result
                    && let Some(pending) = self.receipts.controls.remove(&id)
                {
                    self.fail_pending_control(pending, error);
                }
            }
        }
    }

    pub(super) async fn record_frame(&mut self, dir: Dir, body: Vec<u8>) {
        if self.transport_error.is_some() {
            return;
        }
        let Some(conn) = self.conn.as_mut() else {
            return;
        };
        match conn.journal.append(dir, body) {
            // During daemon shutdown, retain history but don't settle a run,
            // publish new deliveries, or erase the run status/stop intent.
            Ok(record) if !self.d.closing() => self.on_record(record).await,
            Ok(_) => {}
            Err(error) => self.fail_transport(format!("append launch journal: {error}")),
        }
    }

    pub(super) fn reduce_input(
        &mut self,
        record: &Record,
        answer: Option<&demi_protocol::ids::RequestId>,
    ) {
        self.begin_record();
        self.protection.observe_native_idle(false);
        if let Some(codec) = self.codec.as_mut() {
            let Decoded::Events(events) = record::decode(codec.as_mut(), record) else {
                unreachable!("only input is reduced before writing stdin");
            };
            if codec.take_review_boundary() {
                self.end_review();
            }
            // The reducer reflects the journaled input intent at its exact
            // cursor. The registry keeps the claimed answer in Answering
            // until the correlated write actually completes.
            self.emit_record_events(record, events, answer);
        }
        self.checkpoint(record);
    }

    fn begin_record(&self) {
        self.notification_restored.store(true, Ordering::Relaxed);
        self.d.push.live_boundary(&self.d, &self.id);
    }

    fn report_still_eligible(&self, witness: &demi_adapters::driver::ReportWitness) -> bool {
        // transfer_input reduces journaled frames through the adapter *before*
        // adding them to the pipe. Competing commands already fence the
        // witness there; an unflushed read-only turn stats probe must not.
        // Staged input has not passed through the adapter yet.
        let runtime = self.runtime();
        !runtime.writer_in_transition()
            && runtime.turn_input_clear()
            && !runtime.compaction_queued
            && self.conn.as_ref().is_some_and(|c| !c.has_staged_input())
            && self
                .d
                .report_check(&self.id, self.launch)
                .is_ok_and(|check| {
                    check.is_some_and(|c| c.eligible && c.authority == witness.authority)
                })
    }

    async fn on_record(&mut self, r: Record) {
        self.begin_record();
        let Some(codec) = self.codec.as_mut() else {
            return;
        };
        let mut requeue = Vec::new();
        let mut cleared = Vec::new();
        let mut settled = false;
        // Receipts are answered once this record's events (a `started`
        // receipt's running status) are persisted and published.
        let mut receipts = Vec::new();
        let previous_run = match r.dir {
            Dir::Out | Dir::Oversized { .. } => Some(codec.run_generation()),
            Dir::In => unreachable!("input is reduced before writing stdin"),
            Dir::Tick => {
                self.tick_for = None;
                None
            }
        };
        let events = match record::decode(codec.as_mut(), &r) {
            Decoded::Events(events) => {
                if codec.take_review_boundary() {
                    self.end_review();
                }
                Display::events(events)
            }
            Decoded::Stdout(decoded) => {
                let generation = codec.run_generation();
                if Some(generation) != previous_run {
                    // Only live evidence of a new outer run supersedes an
                    // earlier blocker. Never clear it on Send admission, a
                    // failed receipt or journal replay. This actor serializes
                    // the new start before any later settlement.
                    match self.d.reg.supersede_handoff(&self.id) {
                        Ok(true) => self.d.publish_replayed_row(&self.id),
                        Ok(false) => {}
                        Err(e) => eprintln!("demid: {}: supersede handoff: {e}", self.id),
                    }
                    self.d.push.run_started(&self.d, &self.id, generation);
                }
                let mut display = Display::default();
                let mut topic_reply = None;
                for output in decoded {
                    let effect = match display.observe(output) {
                        Observed::Event(event) => {
                            if let Some(excerpt) = owner_prompt(event) {
                                self.owner_prompt = Some(excerpt);
                            }
                            continue;
                        }
                        Observed::Hydrated(entries) => {
                            self.attach.awaiting_hydrate = false;
                            let empty = entries.is_empty();
                            for e in std::mem::take(entries) {
                                self.transcript.apply(e.at, &e.update);
                            }
                            self.idle_after_hydrate();
                            if let Some(l) = &mut self.attach.lease
                                && l.status.state == LeaseState::Resuming
                            {
                                // An empty projection alone cannot prove that Pi
                                // left the session unchanged (e.g. a branch move).
                                let unchanged = empty
                                    && l.since.is_some()
                                    && self.d.reg.require_agent(&self.id).is_ok_and(|a| {
                                        self.d.cfg.harness.entry_tail(&a.session_ref) == l.since
                                    });
                                l.status.state = LeaseState::Completed;
                                if let Err(e) =
                                    self.d.reg.save_lease_with_proof(&self.id, l, unchanged)
                                {
                                    self.attach_failed(e);
                                }
                            }
                            self.d.publish_row(&self.id);
                            continue;
                        }
                        Observed::Effect(effect) => effect,
                    };
                    match effect {
                        Output::Event(_) | Output::Hydrated(Ok(_)) => {
                            unreachable!("display output was already observed")
                        }
                        Output::Probed => self.checking_idle = false,
                        Output::Review(witness) => {
                            self.d.artifacts.observe_review(
                                &self.id,
                                &mut self.receipts.reviews,
                                witness,
                            );
                        }
                        Output::TurnEnded => {
                            if let Some(late) = &mut self.fresh_drain {
                                *late = true;
                            }
                            if self
                                .stats_at
                                .is_none_or(|at| at.elapsed() >= TURN_STATS_EVERY)
                            {
                                self.want_stats = true;
                            }
                        }
                        o @ (Output::Accepted { .. } | Output::Control { .. }) => receipts.push(o),
                        Output::TopicReply(witness) => topic_reply = Some(witness),
                        Output::Settled(mut settlement) => {
                            self.end_review();
                            self.receipts
                                .reviews
                                .retain(|id, _| self.pending_prompts.contains(id));
                            // An outcome is optional metadata. Losing its witness must
                            // never suppress the underlying result or its delivery.
                            settlement.report =
                                settlement.report.filter(|w| self.report_still_eligible(w));
                            let owner_prompt = self.owner_prompt.take();
                            // Persist before advancing the launch cursor.
                            let result = self.record().and_then(|a| {
                                self.d.reg.settle_with_topic(
                                    &a,
                                    self.launch,
                                    r.seq,
                                    r.at,
                                    settlement,
                                    owner_prompt,
                                    topic_reply.take().as_ref(),
                                )
                            });
                            if let Err(error) = result {
                                self.fail_transport(error);
                                return;
                            }
                            self.d.deliveries.settled(&self.id);
                            self.d.notifications.parent_settled(&self.d, &self.id);
                            self.protection.settled(generation);
                            settled = true;
                            self.d.push.settled(&self.d, &self.id, self.launch);
                        }
                        Output::Hydrated(Err(e)) => {
                            self.attach.awaiting_hydrate = false;
                            self.idle_after_hydrate();
                            self.attach_failed(e);
                            self.d.publish_row(&self.id);
                        }
                        Output::QueueClearFailed { request_id, error } => {
                            if let Some(clearing) = self.receipts.clearing.remove(&request_id)
                                && let Some(reply) = clearing.reply
                            {
                                let _ = reply.send(Err(error));
                            }
                        }
                        Output::QueueCleared {
                            request_id,
                            owner,
                            others,
                            warning,
                        } => {
                            let Some(clearing) = self.receipts.clearing.remove(&request_id) else {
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
                                let result = self.cleared_queue_receipt(
                                    texts,
                                    warning,
                                    clearing.guarded_interrupt,
                                );
                                cleared.push((r, result));
                            }
                        }
                    }
                }
                display
            }
        };
        let driver_busy = self.codec.as_ref().is_some_and(|c| c.is_busy());
        if let Some(late) = &mut self.fresh_drain {
            *late |= driver_busy
                || settled
                || events.iter_events().any(|event| match event {
                    AgentEvent::Status { status, .. } => status.is_mid_turn(),
                    AgentEvent::InteractionOpen(_) => true,
                    AgentEvent::Queue(messages) => !messages.is_empty(),
                    AgentEvent::Update(
                        SessionUpdate::UserMessageChunk(_)
                        | SessionUpdate::AgentMessageChunk(_)
                        | SessionUpdate::AgentThoughtChunk(_)
                        | SessionUpdate::ToolCall(_)
                        | SessionUpdate::ToolCallUpdate(_)
                        | SessionUpdate::CompactionUpdate(_),
                    ) => true,
                    _ => false,
                });
        }
        if driver_busy {
            self.awaiting_input = false;
        }
        if events.iter_events().any(resets_idle_baseline) {
            self.idle_since = None;
        }
        let rate_limited = events.iter_events().any(|event| {
            matches!(
                event,
                AgentEvent::Status {
                    status: RunStatus::RateLimited,
                    ..
                }
            )
        });
        // Extension status/widgets and the queue also live on the row.
        let mut live_ui_changed = false;
        for e in events.iter_events() {
            live_ui_changed |= self.d.reg.apply_live_event(&self.id, e);
        }
        if live_ui_changed {
            self.d.publish_row(&self.id);
        }
        let publish_settlement = settled
            && !events
                .iter_events()
                .any(|event| matches!(event, AgentEvent::Status { .. }));
        self.emit_record_events(&r, events.steps().map(Step::into_event), None);
        // Settlement can change the project projection even with a deduped
        // status. Publish a row invalidation without a second push/status edge.
        if publish_settlement {
            self.d.publish_replayed_row(&self.id);
        }
        if rate_limited {
            self.begin_rate_limit_stop();
        }
        self.checkpoint(&r);
        for (reply, result) in cleared {
            let _ = reply.send(result);
        }
        // Accepted may follow Control for the same Pi response. Commit the
        // pending prompt marker before releasing either caller.
        for receipt in &receipts {
            if let Output::Accepted { id, .. } = receipt {
                self.prompt_received(id);
            }
        }
        for receipt in receipts {
            if let Output::Accepted { id, result } = receipt {
                if result.is_err() {
                    self.receipts.reviews.remove(&id);
                }
                if let Some(receipt) = self.receipts.delivery.remove(&id) {
                    // The director can open a question on the very next
                    // frame. Record this input before releasing the router,
                    // not asynchronously when its route is marked delivered.
                    if result.is_ok() {
                        self.d
                            .deliveries
                            .accepted(&self.id, &receipt.result_ids, false);
                    }
                    let _ = receipt.reply.send(result);
                }
            } else if let Output::Control { request_id, result } = receipt {
                self.control_response(request_id, result).await;
            }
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
        self.after_record().await;
    }

    fn checkpoint(&mut self, record: &Record) {
        self.last_seq = record.seq;
        self.last_at = Some(record.at);
        if let Err(e) = self.d.reg.set_last_seq(&self.id, self.launch, record.seq) {
            eprintln!("demid: {}: {e}", self.id);
        }
    }

    /// Follow-up actions once a live record is in.
    async fn after_record(&mut self) {
        if self.fresh_drain.is_some() {
            // EOF is already committed. Continue journaling and accounting
            // for old output but never write a stats probe to the old writer.
            return;
        }
        if std::mem::take(&mut self.want_stats) {
            self.stats_at = Some(Instant::now());
            let _ = self.write_cmd(HarnessCommand::GetStats).await;
        }
        let ready = self.runtime().ready_for_post_record_actions();
        if ready && std::mem::take(&mut self.want_diffstat) {
            self.snapshot_diffstat().await;
        }
        if ready
            && !self.runtime().compacting
            && let Some(s) = self.stopping.as_mut()
            && s.mode == StopMode::Park
            && !s.escalated
        {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    fn emit_record_events(
        &mut self,
        record: &Record,
        events: impl IntoIterator<Item = AgentEvent>,
        answer: Option<&demi_protocol::ids::RequestId>,
    ) {
        for (cursor, event) in record::indexed(self.launch, record.seq, None, events) {
            let pending_answer = matches!(&event, AgentEvent::InteractionClose { request_id, outcome: demi_protocol::interaction::CloseOutcome::Answered } if Some(request_id) == answer);
            self.emit(cursor, record.at, event, true, !pending_answer);
        }
    }

    fn emit(
        &mut self,
        cursor: Cursor,
        at: Timestamp,
        event: AgentEvent,
        live: bool,
        persist_close: bool,
    ) {
        if live && matches!(&event, AgentEvent::Queue(messages) if !messages.is_empty()) {
            self.protection.observe_native_idle(false);
        }
        let reg = &self.d.reg;
        let previous_status = self.status;
        let mut new_request = false;
        let mut row = false;
        let r = match &event {
            AgentEvent::Update(u) => {
                if live {
                    self.observe_topic_opening(cursor, u);
                }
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
                reg.open_request(req, self.launch).map(|new| {
                    new_request = new;
                    if new
                        && live
                        && let Some(lead) = self.d.deliveries.native_decision(&self.id, &req.id)
                    {
                        self.d.publish_replayed_row(&lead);
                    }
                })
            }
            AgentEvent::InteractionClose {
                request_id,
                outcome,
            } if persist_close => {
                row = true;
                reg.close_request(request_id, *outcome)
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("demid: {}: {e}", self.id);
        }
        if live {
            if new_request || !matches!(&event, AgentEvent::InteractionOpen(_)) {
                self.d
                    .notifications
                    .observe(&self.d, &self.id, previous_status, &event);
            }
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
        self.ring.lock().unwrap().push(env.clone());
        let _ = self.d.bus.send(Notification::Event(env));
        if row {
            self.d.publish_row(&self.id);
        }
    }

    /// The harness is gone: close what it left open.
    fn finish_launch(&mut self) {
        self.d.deliveries.settled(&self.id);
        self.compaction_queued = 0; // Unattempted input now requires Send or Resume.
        // The process's extension UI and
        // queue went with it.
        if self.d.reg.end_live_process(&self.id) {
            self.d.publish_row(&self.id);
        }
        self.end_review();
        self.receipts.release_on_exit();
        if let Some(mut codec) = self.codec.take() {
            let at = self.last_at.unwrap_or_else(now);
            for (cursor, event) in
                record::indexed(self.launch, self.last_seq, self.cursor, codec.finish())
            {
                self.emit(cursor, at, event, false, true);
            }
        }
    }

    /// Finished launches retain neither transcript data nor replay-ring data;
    /// a subscriber behind the last event replays from the logs.
    fn release_history(&mut self) {
        self.transcript = Transcript::default();
        *self.ring.lock().unwrap() = Ring::starting_after(self.cursor);
    }

    pub(super) fn save_stderr_tail(&mut self) {
        if let Some(conn) = self.conn.as_mut()
            && !conn.stderr_tail.is_empty()
        {
            let dir = self.d.cfg.paths.agent_dir(&self.id);
            if let Err(error) = writer::write_atomic(
                &dir.join(stderr_log(self.launch)),
                conn.stderr_tail.make_contiguous(),
            ) {
                eprintln!("demid: {}: persist stderr tail: {error}", self.id);
            }
        }
    }

    async fn finish_process(&mut self) {
        self.save_stderr_tail();
        let status = self.conn.take().and_then(|c| c.reaped);
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        let d = self.d.clone();
        // Whichever happens first under admission—the completed launch or
        // daemon shutdown—owns the terminal classification. Do not hold the
        // gate while waiting on I/O or while draining the admission queue.
        let (stopping, reaped, parked) = {
            let _gate = d.admission.lock().unwrap();
            if d.closing() {
                return;
            }
            self.classify_reaped_guard(status)
        };
        d.publish_row(&self.id);
        d.drain_queue();
        self.release_history();
        if let Some(stopping) = stopping {
            let receipt = if reaped {
                Ok(())
            } else {
                Err("writer stopped without proof of harness reap".into())
            };
            for reply in stopping.replies {
                let _ = reply.send(receipt.clone());
            }
            if let Some(reply) = stopping.tree_park_reply {
                let _ = reply.send(if reaped && !parked {
                    Err("writer stopped but Park did not settle as parked".into())
                } else {
                    receipt
                });
            }
        }
        self.snapshot_diffstat().await;
    }

    fn classify_reaped_guard(
        &mut self,
        status: Option<std::process::ExitStatus>,
    ) -> (Option<super::Stopping>, bool, bool) {
        let dir = self.d.cfg.paths.agent_dir(&self.id);
        let generation = format!("headless-{}", self.launch);
        let proved =
            writer::proof(&dir, &generation).is_ok_and(|proof| proof == Some(Proof::Reaped));
        let released = self.d.writer_busy(&self.id).is_ok_and(|busy| !busy);
        let confirmed = proved && released;
        let stopping = self.stopping.take();
        let stop = stopping.as_ref().map(|s| s.terminal_lifecycle());
        let before = if self.pending_prompts.is_empty() || self.status.is_mid_turn() {
            self.status
        } else {
            RunStatus::Thinking
        };
        let mut receipt = None;
        if proved && let Some(status) = status {
            let signal = status
                .signal()
                .and_then(|n| nix::sys::signal::Signal::try_from(n).ok())
                .map(|s| s.to_string());
            // Legacy exit artifacts use Unix seconds (unlike journal records).
            let info = serde_json::json!({"code": status.code(), "signal": signal, "lastSeq": self.last_seq, "at": now().0 / 1_000});
            receipt = serde_json::from_value::<ExitReceipt>(info.clone()).ok();
            if let Err(error) = writer::write_atomic(
                &dir.join(exit_json(self.launch)),
                format!("{info}\n").as_bytes(),
            )
            .map_err(crate::util::ctx("persist launch exit"))
            .and_then(|()| self.d.reg.set_launch_exit(&self.id, self.launch, &info))
            {
                eprintln!("demid: {}: {error}", self.id);
            }
        }
        self.finish_launch();
        if let Err(error) = self.d.reg.expire_requests(&self.id) {
            eprintln!("demid: {}: expire requests: {error}", self.id);
        }
        let _ = self.set_run_status(RunStatus::Idle);
        let transport_error = self.transport_error.take();
        let lifecycle = if confirmed && let Some(stop) = stop {
            stop
        } else if let Some(message) = transport_error {
            Lifecycle::Failed { message }
        } else {
            crate::daemon::conclude_launch(&dir, self.launch, confirmed, None, receipt.as_ref())
        };
        if matches!(lifecycle, Lifecycle::Interrupted { .. }) {
            let _ = self
                .d
                .reg
                .set_last_status_before_interrupt(&self.id, Some(before));
        }
        self.pending_prompts.clear();
        self.awaiting_input = false;
        let parked = match self.d.reg.set_lifecycle(&self.id, &lifecycle) {
            Ok(()) if confirmed => {
                self.persist_stop(None);
                matches!(lifecycle, Lifecycle::Parked { .. })
            }
            Ok(()) => false,
            Err(error) => {
                eprintln!("demid: {}: {error}", self.id);
                false
            }
        };
        (stopping, confirmed, parked)
    }
}
