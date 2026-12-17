use super::*;
use crate::agent::connected_actor::ConnectedActor;
use crate::daemon::test_support::{director_record, record};
use crate::journal::Dir;
use demi_adapters::pi::PiCodec;
use demi_protocol::chat::{ChatBlockKey, ChatBlockKind, ChatStateParams};
use demi_protocol::topics::{
    DirectorTopicHistoryParams, DirectorTopicStart, DirectorTopicsParams, ProjectTopic,
    TopicCreateParams, TopicHistoryParams, TopicId, TopicOrigin, TopicScope,
};
use serde_json::{Value, json};

#[tokio::test]
async fn busy_send_refuses_without_writing_and_only_explicit_preflight_refusal_is_durable() {
    for (busy, success) in [(true, Some(false)), (false, Some(false)), (false, None)] {
        let mut connected = ConnectedActor::for_agent(director_record("director".into()));
        let a = &mut connected.actor;
        a.codec = Some(Box::new(PiCodec::new(
            a.id.clone(),
            a.launch,
            "session",
            "/unused",
        )));
        let topic = topic(a);
        if busy {
            output(a, json!({"type":"agent_start"})).await;
        }
        let (reply, receipt) = oneshot::channel();
        a.send_topic(
            TopicSendParams {
                conversation_generation: None,
                scope: topic.scope.clone(),
                topic_id: topic.id.clone(),
                operation_id: crate::util::ulid(),
                text: "Stay here".into(),
            },
            reply,
        )
        .await;
        if !busy {
            let sent: Value = serde_json::from_str(&connected.stdin_write().await).unwrap();
            output(&mut connected.actor, json!({"type":"response","command":"prompt","id":sent["id"],"success":success,"error":"no model selected"})).await;
        }
        let error = receipt.await.unwrap().unwrap_err();
        let page = connected
            .actor
            .d
            .reg
            .topic_history(TopicHistoryParams {
                scope: topic.scope,
                topic_id: topic.id,
                before: None,
            })
            .unwrap();
        match (busy, success) {
            (true, _) => {
                assert!(matches!(error, TopicSendError::Refused(_)));
                assert!(page.exchanges.is_empty());
            }
            (false, Some(false)) => {
                assert!(matches!(error, TopicSendError::Refused(_)));
                assert_eq!(page.exchanges[0].state, TopicSendState::Refused);
            }
            (false, _) => {
                assert!(matches!(error, TopicSendError::Unconfirmed(_)));
                assert_eq!(page.exchanges[0].state, TopicSendState::Unconfirmed);
            }
        }
    }
}

#[tokio::test]
async fn queued_topic_receipt_survives_client_loss_and_clear_does_not_restore_into_general() {
    let mut connected = ConnectedActor::for_agent(director_record("director".into()));
    let a = &mut connected.actor;
    a.codec = Some(Box::new(PiCodec::new(
        a.id.clone(),
        a.launch,
        "session",
        "/unused",
    )));
    let topic = topic(a);
    let (reply, receipt) = oneshot::channel();
    let draft = "Only in this topic";
    let operation_id = crate::util::ulid();
    a.send_topic(
        TopicSendParams {
            conversation_generation: None,
            scope: topic.scope.clone(),
            topic_id: topic.id.clone(),
            operation_id: operation_id.clone(),
            text: draft.into(),
        },
        reply,
    )
    .await;
    drop(receipt);
    let sent: Value = serde_json::from_str(&connected.stdin_write().await).unwrap();
    let a = &mut connected.actor;
    output(
        a,
        json!({"type":"queue_update","steering":[],"followUp":[sent["message"]]}),
    )
    .await;
    output(a, json!({"type":"response","command":"prompt","id":sent["id"],"success":true,"data":{"disposition":"queued"}})).await;
    let (reply, receipt) = oneshot::channel();
    a.dequeue(reply).await;
    let clear: Value = serde_json::from_str(&connected.stdin_write().await).unwrap();
    let a = &mut connected.actor;
    assert_eq!(clear["type"], "clear_queue");
    output(
        a,
        json!({"type":"queue_update","steering":[],"followUp":[]}),
    )
    .await;
    output(a, json!({"type":"response","command":"clear_queue","id":clear["id"],"success":true,"data":{"steering":[],"followUp":[sent["message"]]}})).await;
    assert!(
        receipt.await.unwrap().is_err(),
        "unknown queue rows cannot return scoped text as General input"
    );
    let (reply, receipt) = oneshot::channel();
    a.send_topic(
        TopicSendParams {
            conversation_generation: None,
            scope: topic.scope.clone(),
            topic_id: topic.id.clone(),
            operation_id,
            text: draft.into(),
        },
        reply,
    )
    .await;
    assert!(matches!(
        receipt.await.unwrap(),
        Err(TopicSendError::Refused(_))
    ));
    let page =
        a.d.reg
            .topic_history(TopicHistoryParams {
                scope: topic.scope,
                topic_id: topic.id,
                before: None,
            })
            .unwrap();
    assert_eq!(page.exchanges.len(), 1);
    let exchange = &page.exchanges[0];
    assert_eq!(exchange.text, draft);
    assert!(exchange.opening.is_none() && exchange.reply.is_none());
}

fn marker(kind: &str, attempt: u32) -> Value {
    json!({"type":"extension_ui_request","method":"setStatus","statusKey":"demi.project_origin.v1",
           "statusText":json!({"kind":kind,"epoch":"test-epoch","attempt":attempt}).to_string()})
}

async fn output(a: &mut Actor, record: Value) {
    a.record_frame(Dir::Out, record.to_string().into_bytes())
        .await;
}

fn topic(a: &mut Actor) -> ProjectTopic {
    let mut lead = record("lead".into());
    lead.parent_id = Some(a.id.clone());
    lead.spec.parent_id = lead.parent_id.clone();
    a.d.reg.insert_agent(&lead).unwrap();
    let scope = TopicScope {
        director_id: a.id.clone(),
        lead_id: lead.id,
    };
    a.d.reg
        .create_topic(TopicCreateParams {
            scope,
            title: "Check the address".into(),
        })
        .unwrap()
}

#[tokio::test]
async fn topic_send_uses_real_pi_codec_and_only_manifest_proven_reply() {
    for (director_origin, case) in [
        (false, "exact"),
        (false, "extra user"),
        (true, "exact"),
        (true, "extra user"),
        (true, "different boundaries"),
    ] {
        let mut connected = ConnectedActor::for_agent(director_record("director".into()));
        let a = &mut connected.actor;
        a.codec = Some(Box::new(PiCodec::new(
            a.id.clone(),
            a.launch,
            "session",
            "/unused",
        )));
        output(a, marker("ready", 0)).await;
        let (reply, receipt) = oneshot::channel();
        let operation_id = crate::util::ulid();
        let body = "  Hi: what changed?\n\n";
        let (topic_id, topic_key) = if director_origin {
            let director_id = a.id.clone();
            let listed =
                a.d.reg
                    .director_topics(DirectorTopicsParams {
                        director_id: director_id.clone(),
                    })
                    .unwrap();
            assert!(listed.topics.is_empty());
            let topic_id = TopicId(crate::util::ulid());
            a.send_director_topic(
                DirectorTopicSendParams {
                    conversation_generation: None,
                    director_id,
                    topic_id: topic_id.clone(),
                    operation_id: operation_id.clone(),
                    text: body.into(),
                    create: Some(DirectorTopicStart {
                        session_guard: listed.session_guard,
                        origin: TopicOrigin::Director,
                    }),
                },
                reply,
            )
            .await;
            (topic_id, "topicOriginV2")
        } else {
            let topic = topic(a);
            a.send_topic(
                TopicSendParams {
                    conversation_generation: None,
                    scope: topic.scope,
                    topic_id: topic.id.clone(),
                    operation_id: operation_id.clone(),
                    text: body.into(),
                },
                reply,
            )
            .await;
            (topic.id, "topicOrigin")
        };
        let wire: Value = serde_json::from_str(&connected.stdin_write().await).unwrap();
        assert_eq!(wire["type"], "prompt");
        assert!(wire["streamingBehavior"].is_null());
        let meta = &wire["_meta"]["demi"];
        assert_eq!(meta[topic_key]["operationId"], operation_id);
        if director_origin {
            assert!(meta.get("topicOrigin").is_none());
            assert!(meta[topic_key]["scope"].get("leadId").is_none());
            assert!(
                wire["message"]
                    .as_str()
                    .unwrap()
                    .contains("\"subject\":\"Hi: what changed?\"")
            );
        } else {
            assert!(meta.get("topicOriginV2").is_none());
            assert_eq!(meta[topic_key]["scope"]["leadId"], "lead");
        }
        assert!(wire["message"].as_str().unwrap().ends_with(body));
        let a = &mut connected.actor;
        output(a, marker("prepared", 1)).await;
        output(a, json!({"type":"response","id":wire["id"],"command":"prompt","success":true,"data":{"disposition":"started"}})).await;
        assert_eq!(receipt.await.unwrap().unwrap(), Disposition::Sent);
        output(a, marker("running", 1)).await;
        let user = json!({"role":"user","content":[{"type":"text","text":wire["message"]}],"timestamp":101});
        let mut assistant = json!({"role":"assistant","content":[{"type":"text","text":"Precise "},{"type":"text","text":"result"}],"timestamp":102,"stopReason":"stop"});
        for event in [
            json!({"type":"agent_start"}),
            json!({"type":"turn_start"}),
            json!({"type":"message_start","message":user}),
            json!({"type":"message_end","message":user}),
            json!({"type":"message_start","message":assistant}),
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Precise result"}}),
            json!({"type":"message_end","message":assistant}),
            json!({"type":"turn_end"}),
        ] {
            output(a, event).await;
        }
        let mut messages = vec![user];
        if case == "extra user" {
            messages.push(
                json!({"role":"user","content":"unexpected concurrent input","timestamp":103}),
            );
        } else if case == "different boundaries" {
            assistant["content"][0]["text"] = json!("Precise");
            assistant["content"][1]["text"] = json!(" result");
        }
        messages.push(assistant);
        output(
            a,
            json!({"type":"agent_end","willRetry":false,"messages":messages}),
        )
        .await;
        output(a, marker("settled", 1)).await;
        output(a, json!({"type":"agent_settled","aborted":false})).await;
        let page =
            a.d.reg
                .director_topic_history(DirectorTopicHistoryParams {
                    director_id: a.id.clone(),
                    topic_id,
                    before: None,
                })
                .unwrap();
        let params = ChatStateParams {
            id: a.id.clone(),
            keys: vec![
                ChatBlockKey {
                    kind: ChatBlockKind::User,
                    id: "L1u1".into(),
                },
                ChatBlockKey {
                    kind: ChatBlockKind::Assistant,
                    id: "L1m2".into(),
                },
            ],
        };
        let v2 = a.d.reg.chat_state_v2(&params).unwrap();
        assert_eq!(
            v2.topic_links.len(),
            if case == "exact" { 2 } else { 1 },
            "{case}"
        );
        assert!(
            v2.topic_links
                .iter()
                .all(|link| link.link.scope.lead_id.is_none() == director_origin)
        );
        let v1 = a.d.reg.chat_state(&params).unwrap();
        assert_eq!(
            v1.topic_links.len(),
            if director_origin {
                0
            } else {
                v2.topic_links.len()
            }
        );
        let exchange = &page.exchanges[0];
        assert_eq!(exchange.operation_id, operation_id);
        assert_eq!(exchange.text, body);
        assert_eq!(
            exchange.state,
            TopicSendState::Accepted {
                disposition: Disposition::Sent
            }
        );
        assert_eq!(exchange.opening.as_ref().unwrap().message_id, "L1u1");
        if case != "exact" {
            assert!(exchange.reply.is_none());
            assert_eq!(
                a.d.reg.result(&a.id, true).unwrap().unwrap().text,
                "Precise \nresult"
            );
        } else {
            let reply = exchange.reply.as_ref().unwrap();
            assert_eq!(reply.turn, 1);
            assert_eq!(reply.text, "Precise \nresult");
            assert_eq!(reply.source.message_id, "L1m2");
            assert_eq!(reply.source.session, a.record().unwrap().session_ref);
        }
    }
}

#[tokio::test]
async fn director_topic_lost_receipt_is_durable_and_never_reenters_the_pipe() {
    let mut connected = ConnectedActor::for_agent(director_record("director".into()));
    let a = &mut connected.actor;
    a.codec = Some(Box::new(PiCodec::new(
        a.id.clone(),
        a.launch,
        "session",
        "/unused",
    )));
    let listed =
        a.d.reg
            .director_topics(DirectorTopicsParams {
                director_id: a.id.clone(),
            })
            .unwrap();
    let send = DirectorTopicSendParams {
        conversation_generation: None,
        director_id: a.id.clone(),
        topic_id: TopicId(crate::util::ulid()),
        operation_id: crate::util::ulid(),
        text: "Exactly one addressed prompt".into(),
        create: Some(DirectorTopicStart {
            session_guard: listed.session_guard,
            origin: TopicOrigin::Director,
        }),
    };
    let (reply, receipt) = oneshot::channel();
    a.send_director_topic(send.clone(), reply).await;
    let wire: Value = serde_json::from_str(&connected.stdin_write().await).unwrap();
    assert_eq!(wire["type"], "prompt");
    assert_eq!(
        wire["_meta"]["demi"]["topicOriginV2"]["operationId"],
        send.operation_id
    );
    connected.actor.fail_controls("Pi exited without a receipt");
    assert!(matches!(
        receipt.await.unwrap(),
        Err(TopicSendError::Unconfirmed(_))
    ));
    let reread = crate::registry::Registry::open(&connected.actor.d.cfg.paths.db()).unwrap();
    let page = reread
        .director_topic_history(DirectorTopicHistoryParams {
            director_id: send.director_id.clone(),
            topic_id: send.topic_id.clone(),
            before: None,
        })
        .unwrap();
    assert_eq!(page.exchanges.len(), 1);
    let exchange = &page.exchanges[0];
    assert_eq!(exchange.text, send.text);
    assert_eq!(exchange.operation_id, send.operation_id);
    assert_eq!(exchange.state, TopicSendState::Unconfirmed);
    assert!(exchange.opening.is_none() && exchange.reply.is_none());
    let (reply, receipt) = oneshot::channel();
    connected.actor.send_director_topic(send, reply).await;
    assert!(matches!(
        receipt.await.unwrap(),
        Err(TopicSendError::Refused(_))
    ));
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(25),
            connected.stdin_write()
        )
        .await
        .is_err()
    );
}
