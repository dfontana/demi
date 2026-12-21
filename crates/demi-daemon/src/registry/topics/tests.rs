use super::*;
use crate::daemon::test_support::{director_record, record, temp_registry};
use crate::registry::AgentRecord;
use demi_adapters::driver::{Settlement, TopicReplyWitness};

mod director;

fn project(reg: &Registry) -> (AgentRecord, TopicScope) {
    let director = director_record("director".into());
    let mut lead = record("lead".into());
    lead.parent_id = Some(director.id.clone());
    lead.spec.parent_id = lead.parent_id.clone();
    reg.insert_agent(&director).unwrap();
    reg.insert_agent(&lead).unwrap();
    let scope = TopicScope {
        director_id: director.id.clone(),
        lead_id: lead.id,
    };
    (director, scope)
}

fn create(reg: &Registry, scope: &TopicScope) -> ProjectTopic {
    reg.create_topic(TopicCreateParams {
        scope: scope.clone(),
        title: "Ask about \"CSV\"".into(),
    })
    .unwrap()
}

fn submit(topic: &ProjectTopic, op: &str) -> TopicSendParams {
    TopicSendParams {
        conversation_generation: None,
        scope: topic.scope.clone(),
        topic_id: topic.id.clone(),
        operation_id: op.into(),
        text: "  same title is not scope\n \n".into(),
    }
}

fn page(reg: &Registry, topic: &ProjectTopic) -> TopicHistoryPage {
    reg.topic_history(TopicHistoryParams {
        scope: topic.scope.clone(),
        topic_id: topic.id.clone(),
        before: None,
    })
    .unwrap()
}

fn settle(
    reg: &Registry,
    director: &AgentRecord,
    seq: u64,
    message_id: &str,
    text: &str,
    witness: Option<&TopicReplyWitness>,
) {
    reg.settle_with_topic(
        director,
        1,
        seq,
        Timestamp(seq),
        Settlement {
            source_message_id: Some(message_id.into()),
            text: text.into(),
            status: TurnStatus::Done,
            error: None,
            usage: None,
            report: None,
        },
        None,
        witness,
    )
    .unwrap();
}

#[test]
fn history_is_exact_after_reopen_and_duplicate_operation_never_reenters() {
    let (dir, reg) = temp_registry();
    let (director, scope) = project(&reg);
    let first = create(&reg, &scope);
    let second = create(&reg, &scope);
    assert_ne!(first.id, second.id);
    let p = submit(&first, "op-1");
    let session = director.session_ref.clone();
    let (link, text) = reg.begin_topic_send(p.clone(), 1, &session).unwrap();
    assert!(text.ends_with(&p.text));
    assert!(text.contains("Ask about \\\"CSV\\\""));
    assert!(
        reg.begin_topic_send(submit(&second, "op-1"), 1, &session)
            .is_err()
    );
    assert_eq!(
        page(&reg, &first).exchanges[0].state,
        TopicSendState::Unconfirmed
    );
    assert!(page(&reg, &second).exchanges.is_empty());
    let stale = TopicHistoryParams {
        scope: scope.clone(),
        topic_id: second.id.clone(),
        before: Some(p.operation_id.clone()),
    };
    assert!(reg.topic_history(stale).is_err());
    let cursor = Cursor {
        launch: 1,
        seq: 4,
        idx: 1,
    };
    reg.record_topic_opening(&link, cursor, "wrong", "different text")
        .unwrap();
    assert!(page(&reg, &first).exchanges[0].opening.is_none());
    reg.record_topic_opening(&link, cursor, "u1", &text)
        .unwrap();
    reg.record_topic_send(
        &link,
        TopicSendState::Accepted {
            disposition: demi_protocol::daemon::Disposition::Sent,
        },
    )
    .unwrap();
    let exact = "é".repeat(demi_protocol::delivery::RESULT_TEXT_CAP);
    let witness = TopicReplyWitness {
        link,
        opening_id: "u1".into(),
        message_id: "m1".into(),
    };
    settle(&reg, &director, 5, "m1", &exact, Some(&witness));
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert_eq!(
        reg.project_topics(scope).unwrap(),
        vec![second, first.clone()]
    );
    let row = &page(&reg, &first).exchanges[0];
    assert_eq!(row.text, p.text);
    assert_eq!(row.opening.as_ref().unwrap().cursor, cursor);
    let reply = row.reply.as_ref().unwrap();
    assert_eq!(reply.source.session, session);
    assert_eq!(reply.source.message_id, "m1");
    assert_eq!(reply.settlement_id, DeliveryId("director/1/5".into()));
    assert_eq!((reply.turn, &reply.text), (1, &exact));
    let key = |kind, id: &str| ChatBlockKey {
        kind,
        id: id.into(),
    };
    let user = key(ChatBlockKind::User, "u1");
    let answer = key(ChatBlockKind::Assistant, "m1");
    let wrong_role = key(ChatBlockKind::User, "m1");
    let params = demi_protocol::chat::ChatStateParams {
        id: director.id.clone(),
        keys: vec![user.clone(), answer.clone(), wrong_role],
    };
    let links = reg.chat_state(&params).unwrap().topic_links;
    assert_eq!(
        links.iter().map(|l| &l.key).collect::<Vec<_>>(),
        [&user, &answer]
    );
    assert!(links.iter().all(|l| l.link.topic_id == first.id));
    settle(&reg, &director, 6, "m1", "reused identity", None);
    assert!(page(&reg, &first).exchanges[0].reply.is_none());
    let links = reg.chat_state(&params).unwrap().topic_links;
    assert_eq!(links.iter().map(|l| &l.key).collect::<Vec<_>>(), [&user]);
}

#[test]
fn losing_the_lane_retires_topics_even_if_the_ids_are_seen_again() {
    let (_dir, reg) = temp_registry();
    let (_, scope) = project(&reg);
    let topic = create(&reg, &scope);
    reg.with(|c| {
        c.execute(
            "UPDATE agents SET parent_id=NULL WHERE id=?1",
            [&scope.lead_id.0],
        )
    })
    .unwrap();
    assert!(reg.project_topics(scope.clone()).is_err());
    reg.with(|c| {
        c.execute(
            "UPDATE agents SET parent_id=?1 WHERE id=?2",
            params![scope.director_id.0, scope.lead_id.0],
        )
    })
    .unwrap();
    assert!(reg.project_topics(scope.clone()).unwrap().is_empty());
    assert!(
        reg.check_topic_send(&submit(&topic, "old-operation"))
            .is_err()
    );
}
