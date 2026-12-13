//! Submit owner topic input on the director actor and observe the witnessed
//! opening. This path never drains unrelated held drafts or auto-resumes.

use std::sync::atomic::Ordering;

use demi_adapters::command::HarnessCommand;
use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::agent::Lifecycle;
use demi_protocol::daemon::Disposition;
use demi_protocol::ids::Cursor;
use demi_protocol::meta::DemiMeta;
use demi_protocol::topics::{MAX_TOPIC_TEXT_BYTES, TopicLink, TopicSendParams, TopicSendState};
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
    pub link: TopicLink,
    pub disposition: Disposition,
    pub reply: SendReply,
}

impl PendingTopic {
    pub(super) fn unconfirmed(self, error: String) {
        let _ = self.reply.send(Err(TopicSendError::Unconfirmed(error)));
    }
}

impl Actor {
    async fn prepare_topic_send(&mut self, p: &TopicSendParams) -> Result<Disposition> {
        if p.scope.director_id != self.id {
            return Err("topic recipient changed".into());
        }
        let id = p.operation_id.as_bytes();
        if id.len() != 26
            || !matches!(id[0], b'0'..=b'7')
            || !id
                .iter()
                .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(b))
        {
            return Err("send requires a canonical ULID operation ID".into());
        }
        if p.text.trim().is_empty() || p.text.len() > MAX_TOPIC_TEXT_BYTES {
            return Err(format!(
                "topic message must be nonblank and at most {MAX_TOPIC_TEXT_BYTES} bytes"
            ));
        }
        if p.text.trim_start().starts_with('/') {
            return Err("topic messages are conversation text, not slash commands".into());
        }
        self.d.require_open()?;
        self.d.reg.check_topic_send(p)?;
        if self.stopping.is_some() {
            return Err("the director is stopping".into());
        }
        if self.conn.is_none() {
            let rec = self.record()?;
            if !matches!(rec.lifecycle, Lifecycle::Parked { .. }) {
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
            let disposition = self.prepare_topic_send(&p).await?;
            // Check the same target once more after any awaited preparation.
            let session = self.record()?.session_ref;
            let (link, text) = self.d.reg.begin_topic_send(p, self.launch, &session)?;
            Ok::<_, String>((disposition, link, text))
        }
        .await;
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
        let Some(link) = DemiMeta::read(chunk.meta.as_ref()).topic_origin else {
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
