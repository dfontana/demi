//! Owner-only Desk RPCs; not part of the native bridge's tool catalogue.

use demi_protocol::daemon::method::*;
use demi_protocol::topics::*;

use super::*;
use crate::agent::topics::TopicSendError;

impl Refusal for TopicSendError {
    fn into_rpc(self) -> RpcError {
        match self {
            Self::Refused(reason) => no_effect(NoEffect::Refused, reason),
            Self::Unconfirmed(reason) => refused(reason),
        }
    }
}

pub(super) async fn dispatch(
    d: &Arc<Daemon>,
    method: &str,
    input: Value,
    owner: bool,
    implicit_send_generation: Option<u32>,
) -> RpcResult {
    if !owner {
        return Err(no_effect(NoEffect::Refused, "Project Desk is owner-only"));
    }
    match method {
        DIRECTOR_TOPICS => ok(d.reg.director_topics(params(input)?).map_err(refused)?),
        DIRECTOR_TOPIC_HISTORY => ok(d
            .reg
            .director_topic_history(params(input)?)
            .map_err(refused)?),
        DIRECTOR_TOPIC_SEND => {
            let mut p: DirectorTopicSendParams = params(input)?;
            p.conversation_generation = p.conversation_generation.or(implicit_send_generation);
            d.reg
                .check_writable_desk_send(&p)
                .map_err(transaction_write_error)?;
            let director = p.director_id.clone();
            ok(ask(d, &director, |reply| Cmd::SendDirectorTopic {
                params: p,
                reply,
            })
            .await?)
        }
        DIRECTOR_TOPIC_RENAME => {
            let topic = d
                .reg
                .rename_director_topic_on_desk(params(input)?)
                .map_err(transaction_write_error)?;
            d.publish_replayed_row(&topic.director_id);
            ok(topic)
        }
        DIRECTOR_TOPIC_LINK => Err(no_effect(
            NoEffect::Refused,
            "director discussions are read-only",
        )),
        PROJECT_TOPICS => ok(d.reg.project_topics(params(input)?).map_err(refused)?),
        PROJECT_TOPIC_CREATE => {
            let topic = d.reg.create_topic(params(input)?).map_err(refused)?;
            d.publish_replayed_row(&topic.scope.director_id);
            ok(topic)
        }
        PROJECT_TOPIC_HISTORY => ok(d.reg.topic_history(params(input)?).map_err(refused)?),
        PROJECT_TOPIC_SEND => {
            let mut p: TopicSendParams = params(input)?;
            p.conversation_generation = p.conversation_generation.or(implicit_send_generation);
            let director = p.scope.director_id.clone();
            ok(ask(d, &director, |reply| Cmd::SendTopic { params: p, reply }).await?)
        }
        PROJECT_UPDATE_CHECKPOINTS => ok(d.reg.project_updates(params(input)?).map_err(refused)?),
        PROJECT_REPORT => ok(d.reg.project_report(params(input)?).map_err(refused)?),
        PROJECT_ACK_UPDATES => {
            let p: AckUpdatesParams = params(input)?;
            let director = p.director_id.clone();
            let receipt = d
                .reg
                .acknowledge_updates(p)
                .map_err(transaction_write_error)?;
            if !receipt.is_empty() {
                d.publish_replayed_row(&director);
            }
            ok(receipt)
        }
        _ => unreachable!("topic methods are checked at dispatch"),
    }
}
