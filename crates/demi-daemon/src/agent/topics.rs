//! Submit owner topic input on the director actor and observe the witnessed
//! opening. This path never drains unrelated held drafts or auto-resumes.

use std::sync::atomic::Ordering;

use demi_adapters::command::HarnessCommand;
use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::agent::Lifecycle;
use demi_protocol::daemon::Disposition;
use demi_protocol::ids::{AgentId, Cursor};
use demi_protocol::meta::DemiMeta;
use demi_protocol::topics::{
    DirectorTopicSendParams, MAX_TOPIC_TEXT_BYTES, TopicLinkV2, TopicSendParams, TopicSendState,
};
use tokio::sync::oneshot;

use crate::admission::LaunchIntent;

use super::control::PendingControl;
use super::launch::LaunchPrompts;
use super::{Actor, Result};

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub enum TopicSendError {
    Refused(String),
    Unconfirmed(String),
}

pub(crate) type SendReply = oneshot::Sender<std::result::Result<Disposition, TopicSendError>>;

pub(super) struct PendingTopic {
    pub link: TopicLinkV2,
    pub disposition: Disposition,
    pub reply: SendReply,
}

impl PendingTopic {
    pub(super) fn unconfirmed(self, error: String) {
        let _ = self.reply.send(Err(TopicSendError::Unconfirmed(error)));
    }
}

fn canonical_ulid(id: &str) -> bool {
    let id = id.as_bytes();
    id.len() == 26
        && matches!(id[0], b'0'..=b'7')
        && id
            .iter()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(b))
}

impl Actor {
    fn validate_topic_input(&self, director: &AgentId, operation: &str, text: &str) -> Result<()> {
        if director != &self.id {
            return Err("topic recipient changed".into());
        }
        if !canonical_ulid(operation) {
            return Err("send requires a canonical ULID operation ID".into());
        }
        if text.trim().is_empty() || text.len() > MAX_TOPIC_TEXT_BYTES {
            return Err(format!(
                "topic message must be nonblank and at most {MAX_TOPIC_TEXT_BYTES} bytes"
            ));
        }
        if text.trim_start().starts_with('/') {
            return Err("topic messages are conversation text, not slash commands".into());
        }
        self.d.require_open()
    }

    async fn prepare_topic_writer(&mut self, allow_wake: bool) -> Result<Disposition> {
        if self.stopping.is_some() {
            return Err("the director is stopping".into());
        }
        if self.conn.is_none() {
            let rec = self.record()?;
            if !allow_wake || !matches!(rec.lifecycle, Lifecycle::Parked { .. }) {
                return Err("topic recipient has no running writer; start or resume the director explicitly".into());
            }
            if !self
                .relaunch(&rec, LaunchIntent::default(), LaunchPrompts::PreserveHeld)
                .await?
            {
                return Err("director wake queued; topic message was not submitted".into());
            }
            return Ok(Disposition::Relaunched);
        }
        let runtime = self.runtime();
        if runtime.compaction_blocks_live_send()
            || self.attach.awaiting_hydrate
            || !self.rpc_live.load(Ordering::Relaxed)
        {
            return Err("director writer is not ready for topic input".into());
        }
        if !runtime.ready_for_new_turn() {
            return Err(
                "the director is busy; topic messages start from idle and are not queued".into(),
            );
        }
        self.prepare_workspace_for_turn().await?;
        Ok(Disposition::Sent)
    }

    pub(super) async fn send_topic(&mut self, p: TopicSendParams, reply: SendReply) {
        let prepared = async {
            self.validate_topic_input(&p.scope.director_id, &p.operation_id, &p.text)?;
            self.d.reg.check_topic_send(&p)?;
            let disposition = self.prepare_topic_writer(true).await?;
            let session = self.record()?.session_ref;
            let (link, text) = self.d.reg.begin_topic_send(p, self.launch, &session)?;
            Ok((disposition, link, text))
        }
        .await;
        self.write_topic(prepared, reply).await;
    }

    pub(super) async fn send_director_topic(
        &mut self,
        p: DirectorTopicSendParams,
        reply: SendReply,
    ) {
        let prepared = async {
            self.validate_topic_input(&p.director_id, &p.operation_id, &p.text)?;
            if !canonical_ulid(&p.topic_id.0) {
                return Err("send requires a canonical ULID topic ID".into());
            }
            self.d.reg.check_director_topic_send(&p)?;
            let session = self.record()?.session_ref;
            // v2 never wakes, starts, or creates a session on the side.
            let disposition = self.prepare_topic_writer(false).await?;
            let open_or_create = p.create.is_some();
            let (link, text) = self
                .d
                .reg
                .begin_director_topic_send(p, self.launch, &session)?;
            if open_or_create {
                self.d.publish_replayed_row(&self.id);
            }
            Ok((disposition, link, text))
        }
        .await;
        self.write_topic(prepared, reply).await;
    }

    async fn write_topic(
        &mut self,
        prepared: Result<(Disposition, TopicLinkV2, String)>,
        reply: SendReply,
    ) {
        match prepared {
            Err(error) => {
                let _ = reply.send(Err(TopicSendError::Refused(error)));
            }
            Ok((disposition, link, text)) => {
                let pending = PendingTopic {
                    link: link.clone(),
                    disposition,
                    reply,
                };
                let _ = self
                    .write_control(
                        HarnessCommand::SendTopic { text, link },
                        PendingControl::Topic(pending),
                    )
                    .await;
            }
        }
    }

    /// A proven pre-effect refusal for this prompt (before the pipe or at
    /// Pi's explicit preflight). An I/O error or missing reply isn't proof.
    pub(super) fn refuse_topic(&self, pending: PendingTopic, error: String) {
        if let Err(err) = self
            .d
            .reg
            .record_topic_send(&pending.link, TopicSendState::Refused)
        {
            eprintln!("demid: {}: topic refusal receipt: {err}", self.id);
        }
        let _ = pending.reply.send(Err(TopicSendError::Refused(error)));
    }

    pub(super) fn accept_topic(&mut self, pending: PendingTopic, queued: bool) {
        let disposition = if queued {
            Disposition::Queued
        } else {
            pending.disposition
        };
        let state = TopicSendState::Accepted { disposition };
        // The receipt is durable even if the client disconnected while the
        // prompt crossed the pipe. A lost write never becomes a retry queue.
        match self.d.reg.record_topic_send(&pending.link, state) {
            Ok(()) => {
                self.d.publish_replayed_row(&self.id);
                let _ = pending.reply.send(Ok(disposition));
            }
            Err(error) => pending.unconfirmed(error),
        }
    }

    pub(super) fn observe_topic_opening(&self, cursor: Cursor, update: &SessionUpdate) {
        let SessionUpdate::UserMessageChunk(chunk) = update else {
            return;
        };
        let Some(link) = DemiMeta::read(chunk.meta.as_ref()).topic_link() else {
            return;
        };
        let (Some(id), ContentBlock::Text(text)) = (&chunk.message_id, &chunk.content) else {
            return;
        };
        if link.scope.director_id == self.id
            && let Err(error) =
                self.d
                    .reg
                    .record_topic_opening(&link, cursor, &id.to_string(), &text.text)
        {
            eprintln!("demid: {}: topic opening: {error}", self.id);
        }
    }
}
