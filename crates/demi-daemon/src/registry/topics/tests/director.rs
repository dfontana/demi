use super::*;
use demi_protocol::daemon::Disposition;

fn list(reg: &Registry, director_id: &AgentId) -> DirectorTopicsPage {
    reg.director_topics(DirectorTopicsParams {
        director_id: director_id.clone(),
    })
    .unwrap()
}

fn history_for(reg: &Registry, p: &DirectorTopicSendParams) -> TopicHistoryPage {
    reg.director_topic_history(DirectorTopicHistoryParams {
        director_id: p.director_id.clone(),
        topic_id: p.topic_id.clone(),
        before: None,
    })
    .unwrap()
}

fn first(
    reg: &Registry,
    director: &AgentRecord,
    origin: TopicOrigin,
    text: &str,
) -> DirectorTopicSendParams {
    DirectorTopicSendParams {
        conversation_generation: None,
        director_id: director.id.clone(),
        topic_id: TopicId(crate::util::ulid()),
        operation_id: crate::util::ulid(),
        text: text.into(),
        create: Some(DirectorTopicStart {
            origin,
            session_guard: list(reg, &director.id).session_guard,
        }),
    }
}

#[test]
fn current_desk_preserves_legacy_director_evidence_but_refuses_mutation() {
    let (_dir, reg) = temp_registry();
    let (director, scope) = project(&reg);
    let old = first(&reg, &director, TopicOrigin::Director, "Legacy text");
    assert!(
        matches!(reg.check_writable_desk_send(&old), Err(crate::registry::TxError::Refused(ref error)) if error.contains("read-only"))
    );
    assert!(list(&reg, &director.id).topics.is_empty());
    // Seed through the pre-existing writer to emulate a topic saved by a
    // previous runtime, including an unconfirmed operation.
    reg.begin_director_topic_send(old.clone(), 1, &director.session_ref)
        .unwrap();
    let before = history_for(&reg, &old);
    assert!(
        matches!(reg.check_writable_desk_send(&old), Err(crate::registry::TxError::Refused(ref error)) if error.contains("history"))
    );
    let next = DirectorTopicSendParams {
        create: None,
        operation_id: crate::util::ulid(),
        text: "Would send".into(),
        ..old.clone()
    };
    assert!(reg.check_writable_desk_send(&next).is_err());
    assert!(
        reg.rename_director_topic_on_desk(DirectorTopicRenameParams {
            director_id: director.id.clone(),
            topic_id: old.topic_id.clone(),
            expected_title: "Legacy text".into(),
            title: "New title".into()
        })
        .is_err()
    );
    assert_eq!(before, history_for(&reg, &old));
    assert!(
        reg.check_writable_desk_send(&first(
            &reg,
            &director,
            TopicOrigin::Project {
                lead_id: scope.lead_id
            },
            "Project discussion"
        ))
        .is_ok()
    );
}

#[test]
fn lightweight_project_topic_reads_preserve_history_but_neither_send_api_can_write() {
    let (_tmp, reg) = temp_registry();
    let (director, ordinary) = project(&reg);
    let mut lead = record("lightweight".into());
    lead.parent_id = Some(director.id.clone());
    reg.insert_lightweight_project(
        &demi_protocol::project::ProjectCreateParams {
            director_id: director.id.clone(),
            operation_id: crate::util::ulid(),
            text: "Planning".into(),
            model: None,
            thinking: None,
            repository: None,
        },
        &mut lead,
        &crate::admission::LaunchIntent::default(),
        None,
        None,
    )
    .unwrap();
    let scope = TopicScope {
        director_id: director.id.clone(),
        lead_id: lead.id.clone(),
    };
    assert!(
        reg.create_topic(TopicCreateParams {
            scope: scope.clone(),
            title: "Route out".into()
        })
        .is_err()
    );
    assert_eq!(create(&reg, &ordinary).scope, ordinary);

    let old = first(
        &reg,
        &director,
        TopicOrigin::Project {
            lead_id: lead.id.clone(),
        },
        "Already submitted",
    );
    assert!(
        reg.begin_director_topic_send(old.clone(), 1, &director.session_ref)
            .is_err()
    );
    reg.with_tx(|tx| {
        tx.execute(
            "INSERT INTO project_topics(id,director_id,lead_id,title) VALUES(?1,?2,?3,?4)",
            params![
                old.topic_id.0,
                director.id.0,
                lead.id.0,
                "Existing discussion"
            ],
        )?;
        let link = TopicLinkV2 {
            scope: TopicScopeV2 {
                director_id: director.id.clone(),
                lead_id: Some(lead.id.clone()),
            },
            topic_id: old.topic_id.clone(),
            operation_id: old.operation_id.clone(),
        };
        reserve(
            tx,
            &link,
            1,
            &to_json(&director.session_ref),
            "Existing discussion",
            &old.text,
        )?;
        Ok(())
    })
    .unwrap();
    let previously = history_for(&reg, &old);
    assert_eq!(reg.project_topics(scope.clone()).unwrap().len(), 1);
    assert!(
        matches!(reg.check_writable_desk_send(&old), Err(crate::registry::TxError::Refused(ref error)) if error.contains("history"))
    );
    let op = crate::util::ulid();
    let v1 = TopicSendParams {
        conversation_generation: None,
        scope,
        topic_id: old.topic_id.clone(),
        operation_id: op.clone(),
        text: "Do not route out".into(),
    };
    assert!(reg.check_topic_send(&v1).is_err());
    assert!(reg.begin_topic_send(v1, 1, &director.session_ref).is_err());
    let v2 = DirectorTopicSendParams {
        create: None,
        operation_id: op,
        ..old.clone()
    };
    assert!(reg.check_writable_desk_send(&v2).is_err());
    assert!(
        reg.begin_director_topic_send(v2, 1, &director.session_ref)
            .is_err()
    );
    assert_eq!(history_for(&reg, &old), previously);
}

#[test]
fn first_reservation_checks_session_origin_collision_and_duplicate_atomically() {
    let (_dir, reg) = temp_registry();
    let (director, scope) = project(&reg);
    let second = director_record("second".into());
    reg.insert_agent(&second).unwrap();
    let valid = first(
        &reg,
        &director,
        TopicOrigin::Director,
        "  First title\nrest",
    );
    assert!(list(&reg, &director.id).topics.is_empty());
    let mut stale = valid.clone();
    stale.create.as_mut().unwrap().session_guard = list(&reg, &second.id).session_guard;
    assert!(
        reg.begin_director_topic_send(stale, 1, &director.session_ref)
            .is_err()
    );
    let cross_project = first(
        &reg,
        &second,
        TopicOrigin::Project {
            lead_id: scope.lead_id.clone(),
        },
        "Wrong lead",
    );
    assert!(
        reg.begin_director_topic_send(cross_project, 1, &second.session_ref)
            .is_err()
    );
    assert!(list(&reg, &director.id).topics.is_empty());
    assert!(list(&reg, &second.id).topics.is_empty());
    let (link, prompt) = reg
        .begin_director_topic_send(valid.clone(), 1, &director.session_ref)
        .unwrap();
    assert_eq!(link.topic_id, valid.topic_id);
    assert!(link.scope.lead_id.is_none());
    assert!(prompt.ends_with(&valid.text));
    assert_eq!(list(&reg, &director.id).topics[0].title, "First title");
    let mut duplicate = first(
        &reg,
        &director,
        TopicOrigin::Director,
        "Do not reserve a second topic",
    );
    duplicate.operation_id = valid.operation_id.clone();
    assert!(
        reg.begin_director_topic_send(duplicate, 1, &director.session_ref)
            .is_err()
    );
    let mut mismatch = valid.clone();
    mismatch.operation_id = crate::util::ulid();
    mismatch.create.as_mut().unwrap().origin = TopicOrigin::Project {
        lead_id: scope.lead_id,
    };
    assert!(
        reg.begin_director_topic_send(mismatch, 1, &director.session_ref)
            .is_err()
    );
    let mut collision = first(&reg, &second, TopicOrigin::Director, "Attempt to replace");
    collision.topic_id = valid.topic_id.clone();
    assert!(
        reg.begin_director_topic_send(collision, 1, &second.session_ref)
            .is_err()
    );
    assert_eq!(history_for(&reg, &valid).exchanges.len(), 1);
    assert_eq!(list(&reg, &director.id).topics.len(), 1);
    assert!(list(&reg, &second.id).topics.is_empty());
    assert!(
        reg.project_topics(TopicScope {
            director_id: director.id,
            lead_id: AgentId("lead".into())
        })
        .unwrap()
        .is_empty()
    );
}

#[test]
fn association_is_fenced_and_losing_it_does_not_erase_or_change_the_witness() {
    let (dir, reg) = temp_registry();
    let (director, scope) = project(&reg);
    let mut peer = record("peer".into());
    peer.parent_id = Some(director.id.clone());
    peer.spec.parent_id = peer.parent_id.clone();
    reg.insert_agent(&peer).unwrap();
    let p = first(&reg, &director, TopicOrigin::Director, " Keep this title");
    let (proof, prompt) = reg
        .begin_director_topic_send(p.clone(), 1, &director.session_ref)
        .unwrap();
    let link = |lead_id, expected_lead_id| DirectorTopicLinkParams {
        director_id: director.id.clone(),
        topic_id: p.topic_id.clone(),
        lead_id,
        expected_lead_id,
    };
    assert!(
        reg.link_director_topic(link(Some(AgentId("unverified".into())), None))
            .is_err()
    );
    let linked = reg
        .link_director_topic(link(Some(scope.lead_id.clone()), None))
        .unwrap();
    assert_eq!(linked.origin, TopicOrigin::Director);
    assert_eq!(linked.linked_lead_id, Some(scope.lead_id.clone()));
    assert!(
        reg.link_director_topic(link(Some(peer.id.clone()), None))
            .is_err()
    );
    assert!(reg.link_director_topic(link(None, None)).is_err());
    reg.link_director_topic(link(Some(peer.id.clone()), Some(scope.lead_id)))
        .unwrap();
    reg.with(|c| c.execute("UPDATE agents SET parent_id=NULL WHERE id=?1", [&peer.id.0]))
        .unwrap();
    assert!(list(&reg, &director.id).topics[0].linked_lead_id.is_none());
    let lead = reg.agent(&AgentId("lead".into())).unwrap().unwrap();
    reg.link_director_topic(link(Some(lead.id.clone()), None))
        .unwrap();
    reg.remove_agent(&lead.id).unwrap();
    // Even re-use of the exact previous ID does not re-bind the topic.
    reg.insert_agent(&lead).unwrap();
    assert!(list(&reg, &director.id).topics[0].linked_lead_id.is_none());
    assert_eq!(
        list(&reg, &director.id).topics[0].origin,
        TopicOrigin::Director
    );
    let cursor = Cursor {
        launch: 1,
        seq: 2,
        idx: 0,
    };
    reg.record_topic_opening(&proof, cursor, "u1", &prompt)
        .unwrap();
    let proof = TopicReplyWitness {
        link: proof,
        opening_id: "u1".into(),
        message_id: "m1".into(),
    };
    settle(&reg, &director, 3, "m1", "Keep my response", Some(&proof));
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    let page = history_for(&reg, &p);
    assert_eq!(
        page.exchanges[0].reply.as_ref().unwrap().text,
        "Keep my response"
    );
    assert_eq!(page.exchanges[0].opening.as_ref().unwrap().cursor, cursor);
    assert_eq!(page.exchanges[0].text, p.text);
    assert_eq!(proof.link.scope.lead_id, None);
}

#[test]
fn a_refused_first_receipt_does_not_name_the_topic_and_rename_cannot_change_proof() {
    let (_dir, reg) = temp_registry();
    let (director, _) = project(&reg);
    let failed = first(&reg, &director, TopicOrigin::Director, "Refused title");
    let (first, _) = reg
        .begin_director_topic_send(failed.clone(), 1, &director.session_ref)
        .unwrap();
    reg.record_topic_send(&first, TopicSendState::Refused)
        .unwrap();
    let accepted = DirectorTopicSendParams {
        text: format!(
            " \n  Accepted  {}\noriginal multi-line body",
            "é".repeat(100)
        ),
        operation_id: crate::util::ulid(),
        create: None,
        ..failed.clone()
    };
    let (proof, prompt) = reg
        .begin_director_topic_send(accepted.clone(), 1, &director.session_ref)
        .unwrap();
    reg.record_topic_send(
        &proof,
        TopicSendState::Accepted {
            disposition: Disposition::Sent,
        },
    )
    .unwrap();
    let title = &list(&reg, &director.id).topics[0].title;
    assert!(title.starts_with("Accepted é") && title.len() <= MAX_TOPIC_TITLE_BYTES);
    assert!(prompt.contains(title));
    reg.rename_director_topic(DirectorTopicRenameParams {
        director_id: director.id.clone(),
        topic_id: accepted.topic_id.clone(),
        expected_title: title.clone(),
        title: "Renamed".into(),
    })
    .unwrap();
    let cursor = Cursor {
        launch: 1,
        seq: 2,
        idx: 0,
    };
    let rewritten = prompt.replace(title, "Renamed");
    reg.record_topic_opening(&proof, cursor, "forged", &rewritten)
        .unwrap();
    assert!(history_for(&reg, &accepted).exchanges[0].opening.is_none());
    reg.record_topic_opening(&proof, cursor, "proven", &prompt)
        .unwrap();
    let page = history_for(&reg, &accepted);
    assert_eq!(
        page.exchanges[0].opening.as_ref().unwrap().message_id,
        "proven"
    );
    assert_eq!(page.exchanges[0].text, accepted.text);
    assert_eq!(page.exchanges[1].state, TopicSendState::Refused);
    assert_eq!(list(&reg, &director.id).topics[0].title, "Renamed");
}

#[test]
fn v1_v2_project_origin_shares_rows_and_freezes_legacy_null_addresses_on_rename() {
    let (_dir, reg) = temp_registry();
    let (director, scope) = project(&reg);
    let legacy = create(&reg, &scope);
    let old = submit(&legacy, &crate::util::ulid());
    let (proof, prompt) = reg
        .begin_topic_send(old.clone(), 1, &director.session_ref)
        .unwrap();
    // A row from the old daemon has no address_title column value.
    reg.with(|c| {
        c.execute(
            "UPDATE topic_submissions SET address_title=NULL WHERE operation_id=?1",
            [&old.operation_id],
        )
    })
    .unwrap();
    let title = "New name";
    let rename = DirectorTopicRenameParams {
        director_id: director.id.clone(),
        topic_id: legacy.id.clone(),
        expected_title: legacy.title.clone(),
        title: title.into(),
    };
    let stale = DirectorTopicRenameParams {
        expected_title: "a different title".into(),
        ..rename.clone()
    };
    assert!(
        matches!(reg.rename_director_topic(stale), Err(TxError::Refused(message)) if message.contains("title changed"))
    );
    assert_eq!(reg.project_topics(scope.clone()).unwrap()[0], legacy);
    let frozen: Option<String> = reg
        .with(|c| {
            c.query_row(
                "SELECT address_title FROM topic_submissions WHERE operation_id=?1",
                [&old.operation_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        frozen, None,
        "a stale editor must not even freeze legacy evidence"
    );
    let renamed = reg.rename_director_topic(rename.clone()).unwrap();
    assert!(
        matches!(reg.rename_director_topic(rename), Err(TxError::Refused(message)) if message.contains("title changed"))
    );
    assert_eq!(
        renamed.origin,
        TopicOrigin::Project {
            lead_id: scope.lead_id.clone()
        }
    );
    assert_eq!(reg.project_topics(scope.clone()).unwrap()[0].title, title);
    assert!(
        reg.link_director_topic(DirectorTopicLinkParams {
            director_id: director.id.clone(),
            topic_id: legacy.id.clone(),
            lead_id: None,
            expected_lead_id: None,
        })
        .is_err()
    );
    let cursor = Cursor {
        launch: 1,
        seq: 2,
        idx: 0,
    };
    reg.record_topic_opening(&proof, cursor, "old", &prompt)
        .unwrap();
    assert!(page(&reg, &legacy).exchanges[0].opening.is_some());
    let v2_send = DirectorTopicSendParams {
        conversation_generation: None,
        director_id: director.id.clone(),
        topic_id: legacy.id.clone(),
        operation_id: crate::util::ulid(),
        text: "new exchange".into(),
        create: None,
    };
    let (new_proof, new_prompt) = reg
        .begin_director_topic_send(v2_send.clone(), 1, &director.session_ref)
        .unwrap();
    assert_eq!(new_proof.clone().into_project().unwrap().scope, scope);
    assert!(new_prompt.contains("Demi Project Desk address"));
    assert!(new_prompt.contains("\"subject\":\"New name\""));
    assert_eq!(history_for(&reg, &v2_send), page(&reg, &legacy));
    let new_project = first(&reg, &director, renamed.origin, "Another project thread");
    let (created, _) = reg
        .begin_director_topic_send(new_project.clone(), 1, &director.session_ref)
        .unwrap();
    assert!(created.into_project().is_some());
    let v1_list = reg.project_topics(scope).unwrap();
    assert_eq!(v1_list.len(), 2);
    assert_eq!(v1_list[0].id, new_project.topic_id);
    assert_eq!(list(&reg, &director.id).topics.len(), 2);
}

#[test]
fn replacing_the_director_archives_the_original_history_and_unknown_send_without_inheritance() {
    let (dir, reg) = temp_registry();
    let (director, scope) = project(&reg);
    let project_topic = create(&reg, &scope);
    let known = first(
        &reg,
        &director,
        TopicOrigin::Director,
        "Original conversation",
    );
    let (proof, prompt) = reg
        .begin_director_topic_send(known.clone(), 1, &director.session_ref)
        .unwrap();
    let cursor = Cursor {
        launch: 1,
        seq: 2,
        idx: 0,
    };
    reg.record_topic_opening(&proof, cursor, "opening", &prompt)
        .unwrap();
    reg.record_topic_send(
        &proof,
        TopicSendState::Accepted {
            disposition: Disposition::Sent,
        },
    )
    .unwrap();
    let witness = TopicReplyWitness {
        link: proof,
        opening_id: "opening".into(),
        message_id: "answer".into(),
    };
    settle(
        &reg,
        &director,
        3,
        "answer",
        "Verified original answer",
        Some(&witness),
    );
    reg.link_director_topic(DirectorTopicLinkParams {
        director_id: director.id.clone(),
        topic_id: known.topic_id.clone(),
        lead_id: Some(scope.lead_id.clone()),
        expected_lead_id: None,
    })
    .unwrap();
    let unknown = DirectorTopicSendParams {
        operation_id: crate::util::ulid(),
        text: "Lost after pipe write".into(),
        create: None,
        ..known
    };
    let (lost_proof, _) = reg
        .begin_director_topic_send(unknown.clone(), 1, &director.session_ref)
        .unwrap();
    let before = history_for(&reg, &unknown);
    assert_eq!(before.exchanges[0].state, TopicSendState::Unconfirmed);
    assert_eq!(
        before.exchanges[1].reply.as_ref().unwrap().text,
        "Verified original answer"
    );
    let new = director_record("replacement".into());
    assert_eq!(
        reg.replace_director(&director.id, &new, None, None)
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&scope.lead_id)
    );
    drop(reg);

    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert!(list(&reg, &new.id).topics.is_empty());
    assert!(
        reg.director_topics(DirectorTopicsParams {
            director_id: director.id.clone()
        })
        .is_err()
    );
    assert_eq!(history_for(&reg, &unknown), before);
    for (director_id, topic_id) in [
        (new.id.clone(), unknown.topic_id.clone()),
        (director.id.clone(), project_topic.id),
    ] {
        assert!(
            reg.director_topic_history(DirectorTopicHistoryParams {
                director_id,
                topic_id,
                before: None
            })
            .is_err()
        );
    }
    assert!(
        reg.record_topic_send(
            &lost_proof,
            TopicSendState::Accepted {
                disposition: Disposition::Sent
            }
        )
        .is_err()
    );
    assert!(
        reg.rename_director_topic(DirectorTopicRenameParams {
            director_id: director.id.clone(),
            topic_id: unknown.topic_id.clone(),
            expected_title: "Original conversation".into(),
            title: "must not change".into()
        })
        .is_err()
    );
    let mut collision = first(&reg, &new, TopicOrigin::Director, "Do not claim retired ID");
    collision.topic_id = unknown.topic_id.clone();
    assert!(
        reg.begin_director_topic_send(collision, 1, &new.session_ref)
            .is_err()
    );
    assert!(
        reg.begin_director_topic_send(unknown.clone(), 1, &director.session_ref)
            .is_err()
    );
    let state = reg
        .chat_state_v2(&demi_protocol::chat::ChatStateParams {
            id: director.id,
            keys: vec![
                ChatBlockKey {
                    kind: ChatBlockKind::User,
                    id: "opening".into(),
                },
                ChatBlockKey {
                    kind: ChatBlockKind::Assistant,
                    id: "answer".into(),
                },
            ],
        })
        .unwrap();
    assert!(state.topic_links.is_empty());
    assert_eq!(history_for(&reg, &unknown), before);
}

#[test]
fn auto_title_is_bounded_at_unicode_boundaries_and_freezes_the_exact_address() {
    use unicode_width::UnicodeWidthStr;
    let (_dir, reg) = temp_registry();
    let (director, _) = project(&reg);
    let cluster = "👩🏽‍💻";
    let body = format!(
        "\n  One   exact title at a boundary {}\nKeep this unmodified.",
        cluster.repeat(40)
    );
    let p = first(&reg, &director, TopicOrigin::Director, &body);
    let (proof, wire) = reg
        .begin_director_topic_send(p.clone(), 1, &director.session_ref)
        .unwrap();
    let title = "One exact title at a boundary…";
    let raw_address: serde_json::Value =
        serde_json::from_str(wire.lines().nth(1).unwrap()).unwrap();
    assert_eq!(raw_address["subject"], title);
    assert!(wire.ends_with(&body));
    let frozen: String = reg
        .with(|c| {
            c.query_row(
                "SELECT address_title FROM director_topic_submissions WHERE operation_id=?1",
                [&p.operation_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(frozen, title);
    reg.record_topic_opening(
        &proof,
        Cursor {
            launch: 1,
            seq: 2,
            idx: 0,
        },
        "unicode-witness",
        &wire,
    )
    .unwrap();
    assert_eq!(list(&reg, &director.id).topics[0].title, title);
    assert_eq!(history_for(&reg, &p).exchanges[0].text, body);

    let clipped = crate::registry::topics::director::first_title(&cluster.repeat(200));
    assert!(
        clipped.width() <= MAX_AUTO_TOPIC_TITLE_COLUMNS && clipped.len() <= MAX_TOPIC_TITLE_BYTES
    );
    assert!(clipped.strip_suffix('…').unwrap().ends_with(cluster));
    let enormous_cluster = format!("x{}rest", "\u{0301}".repeat(400));
    assert_eq!(
        crate::registry::topics::director::first_title(&enormous_cluster),
        "Discussion…"
    );
}

#[test]
fn opens_pre_v2_profiles_in_place_with_old_chat_state_and_topic_receipts_intact() {
    use crate::registry::{self, authority, chat, turn_results};
    use demi_protocol::chat::ChatStateParams;
    use serde_json::{json, to_value};

    for schema in [registry::SCHEMA_VERSION, authority::SCHEMA_VERSION] {
        // Build the file with the pre-v2 DDL itself, no new columns or tables.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        for ddl in [
            registry::DDL,
            turn_results::DDL,
            super::super::DDL,
            chat::DDL,
            authority::DDL,
        ] {
            old.execute_batch(ddl).unwrap();
        }
        old.execute(
            "INSERT INTO meta(key,value) VALUES('schema_version',?1)",
            [schema],
        )
        .unwrap();
        let director = director_record("root".into());
        let mut lead = record("worker".into());
        lead.parent_id = Some(director.id.clone());
        lead.spec.parent_id = lead.parent_id.clone();
        for a in [&director, &lead] {
            Registry::insert_agent_on(&old, a).unwrap();
        }
        let topic_id = TopicId(crate::util::ulid());
        let operation_id = crate::util::ulid();
        let cursor = Cursor {
            launch: 1,
            seq: 2,
            idx: 0,
        };
        let accepted = TopicSendState::Accepted {
            disposition: Disposition::Sent,
        };
        old.execute("INSERT INTO project_topics(id,director_id,lead_id,title) VALUES(?1,?2,?3,'Legacy title')",
            params![topic_id.0, director.id.0, lead.id.0]).unwrap();
        let old_reply = json!({
            "sourceMessageId":"old-reply", "id":director.id, "name":director.name,
            "turn":1, "status":"done", "text":"historical preview", "truncated":true,
            "session":director.session_ref,"settledAt":124,
        });
        let reply_id = format!("{}/1/3", director.id);
        old.execute(
            "INSERT INTO turn_results(id,launch_n,settle_seq,payload,full_text) VALUES(?1,1,3,?2,?3)",
            params![reply_id, old_reply.to_string(), "historical preview with exact full answer"],
        ).unwrap();
        old.execute("INSERT INTO topic_submissions(operation_id,topic_id,text,submitted_at,state,session,launch,opening_id,opening_cursor,reply_id)
            VALUES(?1,?2,'Historical owner text',123,?3,?4,1,'old-open',?5,?6)", params![operation_id, topic_id.0, to_json(&accepted), to_json(&director.session_ref), to_json(&cursor), reply_id]).unwrap();
        drop(old);

        let reg = Registry::open(&path).unwrap();
        let scope = TopicScope {
            director_id: director.id.clone(),
            lead_id: lead.id.clone(),
        };
        let legacy = reg.project_topics(scope.clone()).unwrap().remove(0);
        assert_eq!(legacy.id, topic_id);
        assert_eq!(legacy.title, "Legacy title");
        let before = page(&reg, &legacy);
        assert_eq!(before.exchanges[0].state, accepted);
        assert_eq!(before.exchanges[0].text, "Historical owner text");
        assert_eq!(before.exchanges[0].opening.as_ref().unwrap().cursor, cursor);
        let reply = before.exchanges[0].reply.as_ref().unwrap();
        assert_eq!(reply.text, "historical preview with exact full answer");
        assert_eq!(reply.source.message_id, "old-reply");
        assert_eq!(reply.settlement_id.0, reply_id);
        let new = first(&reg, &director, TopicOrigin::Director, "New text");
        let (witness, prompt) = reg
            .begin_director_topic_send(new.clone(), 1, &director.session_ref)
            .unwrap();
        reg.record_topic_opening(&witness, Cursor { seq: 3, ..cursor }, "new-open", &prompt)
            .unwrap();
        drop(reg);

        let reg = Registry::open(&path).unwrap();
        assert_eq!(page(&reg, &legacy), before);
        assert_eq!(list(&reg, &director.id).topics.len(), 2);
        let old_key = ChatBlockKey {
            kind: ChatBlockKind::User,
            id: "old-open".into(),
        };
        let new_key = ChatBlockKey {
            kind: ChatBlockKind::User,
            id: "new-open".into(),
        };
        let reply_key = ChatBlockKey {
            kind: ChatBlockKind::Assistant,
            id: "old-reply".into(),
        };
        let params = ChatStateParams {
            id: director.id.clone(),
            keys: vec![old_key.clone(), reply_key.clone(), new_key],
        };
        let old_wire = to_value(reg.chat_state(&params).unwrap()).unwrap();
        assert_eq!(
            old_wire["topicLinks"],
            json!([{
                "key":old_key, "title":"Legacy title",
                "link":{"scope":scope,"topicId":topic_id,"operationId":operation_id},
            },{
                "key":reply_key, "title":"Legacy title",
                "link":{"scope":scope,"topicId":topic_id,"operationId":operation_id},
            }])
        );
        let new_wire = to_value(reg.chat_state_v2(&params).unwrap()).unwrap();
        assert_eq!(new_wire["topicLinks"][0], old_wire["topicLinks"][0]);
        assert_eq!(new_wire["topicLinks"][1], old_wire["topicLinks"][1]);
        assert_eq!(
            new_wire["topicLinks"][2]["link"]["scope"],
            json!({"directorId":director.id})
        );
        assert_eq!(old_wire["blocks"], new_wire["blocks"]);
        let stored: String = reg
            .with(|c| {
                c.query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(stored, schema);
    }
}
