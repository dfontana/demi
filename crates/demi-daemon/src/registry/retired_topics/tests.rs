use super::*;
use crate::daemon::test_support::{director_record, record, temp_registry};
use crate::registry::{self, AgentRecord, Registry, authority, chat, turn_results};
use demi_adapters::driver::Settlement;
use demi_protocol::agent::SessionRef;
use demi_protocol::chat::ChatStateParams;
use demi_protocol::conversation::FreshParams;
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::{Cursor, Timestamp};
use serde_json::{json, to_value};

const LEGACY_STATE: &str = r#"{"kind":"accepted","disposition":"sent"}"#;

fn lead_for(root: &AgentRecord) -> AgentRecord {
    let mut lead = record("lead".into());
    lead.parent_id = Some(root.id.clone());
    lead.spec.parent_id.clone_from(&lead.parent_id);
    lead
}

fn key(kind: ChatBlockKind, id: &str) -> ChatBlockKey {
    ChatBlockKey {
        kind,
        id: id.into(),
    }
}

fn current(reg: &Registry, director: &AgentRecord) -> Vec<HistoricalTopicBlock> {
    reg.chat_state(&ChatStateParams {
        id: director.id.clone(),
        keys: vec![
            key(ChatBlockKind::User, "project-open"),
            key(ChatBlockKind::Assistant, "project-reply"),
            key(ChatBlockKind::User, "director-open"),
            key(ChatBlockKind::Assistant, "director-reply"),
            key(ChatBlockKind::User, "unverified"),
            key(ChatBlockKind::Assistant, "project-open"),
            key(ChatBlockKind::Settlement, "project-reply"),
            key(ChatBlockKind::User, "project-open"),
        ],
    })
    .unwrap()
    .historical_topic_blocks
}

// Synthetic pre-retirement rows, not a replacement for the old writers.
fn seed_project(
    c: &Connection,
    director: &AgentRecord,
    lead: &AgentRecord,
) -> rusqlite::Result<()> {
    c.execute("INSERT INTO project_topics(id,director_id,lead_id,title) VALUES('project',?1,?2,'Legacy title')",
        params![director.id.0, lead.id.0])?;
    let reply = seed_result(c, director, "project-reply", 1, 3)?;
    c.execute("INSERT INTO topic_submissions(operation_id,topic_id,text,submitted_at,state,session,launch,opening_id,opening_cursor,reply_id)
        VALUES('project-operation','project','Historical owner text',123,?1,?2,1,'project-open',?3,?4),
              ('unverified-operation','project','Uncertain text',125,?1,?2,1,'unverified',NULL,NULL)",
        params![LEGACY_STATE, to_json(&director.session_ref), to_json(&Cursor { launch: 1, seq: 2, idx: 0 }), reply])?;
    Ok(())
}

fn seed_director(
    c: &Connection,
    director: &AgentRecord,
    lead: &AgentRecord,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO director_topics(id,director_id,linked_lead_id,title,auto_title)
        VALUES('director-topic',?1,?2,'Old director title',0)",
        params![director.id.0, lead.id.0],
    )?;
    let reply = seed_result(c, director, "director-reply", 2, 5)?;
    c.execute("INSERT INTO director_topic_submissions(operation_id,topic_id,text,submitted_at,state,session,launch,address_title,opening_id,opening_cursor,reply_id)
        VALUES('director-operation','director-topic','Historical owner text',126,?1,?2,1,'Old director title','director-open',?3,?4)",
        params![LEGACY_STATE, to_json(&director.session_ref), to_json(&Cursor { launch: 1, seq: 4, idx: 0 }), reply])?;
    Ok(())
}

fn seed_result(
    c: &Connection,
    director: &AgentRecord,
    source: &str,
    turn: u32,
    seq: u32,
) -> rusqlite::Result<String> {
    let id = format!("{}/1/{seq}", director.id);
    let payload = json!({
        "sourceMessageId":source, "id":director.id, "name":director.name,
        "turn":turn, "status":"done", "text":"historical preview", "truncated":true,
        "session":director.session_ref, "settledAt":124,
    });
    c.execute(
        "INSERT INTO turn_results(id,launch_n,settle_seq,payload,full_text) VALUES(?1,1,?2,?3,'Exact historical answer')",
        params![id, seq, payload.to_string()],
    )?;
    Ok(id)
}

#[test]
fn opens_pre_director_topic_profiles_without_dropping_old_rows_or_inventing_proof() {
    for schema in [registry::SCHEMA_VERSION, authority::SCHEMA_VERSION] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        // The pre-director schema lacks the newer tables and compatibility columns.
        for ddl in [
            registry::DDL,
            turn_results::DDL,
            DDL,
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
        let root = director_record("root".into());
        let lead = lead_for(&root);
        for agent in [&root, &lead] {
            Registry::insert_agent_on(&old, agent).unwrap();
        }
        seed_project(&old, &root, &lead).unwrap();
        drop(old);

        for _ in 0..2 {
            let reg = Registry::open(&path).unwrap();
            let stored: (String, String, String, Option<String>) = reg
                .with(|c| {
                    c.query_row(
                "SELECT meta.value,s.text,s.state,s.address_title FROM meta, topic_submissions s
                 WHERE key='schema_version' AND s.operation_id='project-operation'", [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
                })
                .unwrap();
            assert_eq!(
                stored,
                (
                    schema.into(),
                    "Historical owner text".into(),
                    LEGACY_STATE.into(),
                    None
                )
            );
            let proof = to_value(current(&reg, &root)).unwrap();
            assert_eq!(
                proof,
                json!([
                    {"key":{"kind":"user","id":"project-open"},"directorId":root.id,"leadId":lead.id,"operationId":"project-operation"},
                    {"key":{"kind":"assistant","id":"project-reply"},"directorId":root.id,"leadId":lead.id,"operationId":"project-operation"},
                ])
            );
        }
    }
}

#[test]
fn both_origins_keep_exact_current_scope_and_duplicate_source_fences() {
    let (_dir, reg) = temp_registry();
    let root = director_record("root".into());
    let peer = director_record("peer".into());
    let lead = lead_for(&root);
    for agent in [&root, &peer, &lead] {
        reg.insert_agent(agent).unwrap();
    }
    assert!(!reg.with(|c| has_current_openings(c, &root.id)).unwrap());
    reg.with(|c| {
        seed_project(c, &root, &lead)?;
        seed_director(c, &root, &lead)
    })
    .unwrap();
    let initial = current(&reg, &root);
    assert_eq!(initial.len(), 4);
    assert_eq!(initial[0].lead_id.as_ref(), Some(&lead.id));
    assert_eq!(initial[1].operation_id, initial[0].operation_id);
    assert!(initial[2].lead_id.is_none() && initial[3].lead_id.is_none());
    assert_eq!(initial[2].operation_id, initial[3].operation_id);
    assert!(current(&reg, &peer).is_empty());
    assert!(current(&reg, &lead).is_empty());
    let empty = reg
        .chat_state(&ChatStateParams {
            id: peer.id,
            keys: vec![],
        })
        .unwrap();
    assert_eq!(
        to_value(empty).unwrap(),
        json!({"allActivity": false, "blocks": []})
    );

    // An ordinary later result can reuse a historical assistant ID. It never
    // attaches to a submission, and invalidates the old ambiguous identity.
    reg.settle(
        &root,
        1,
        6,
        Timestamp(130),
        Settlement {
            source_message_id: Some("project-reply".into()),
            status: TurnStatus::Done,
            text: "ordinary reply".into(),
            error: None,
            usage: None,
            report: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(
        current(&reg, &root),
        [initial[0].clone(), initial[2].clone(), initial[3].clone()]
    );
    // Stale project origin is removed; a director origin does not inherit
    // its mutable association as scope, and the association is unlinked.
    reg.with(|c| c.execute("UPDATE agents SET parent_id=NULL WHERE id=?1", [&lead.id.0]))
        .unwrap();
    assert_eq!(current(&reg, &root), initial[2..]);
    let linked: Option<String> = reg
        .with(|c| {
            c.query_row("SELECT linked_lead_id FROM director_topics", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert!(linked.is_none());
}

#[test]
fn rotation_preserves_frozen_rows_but_invalidates_old_keys_and_replacement_cleans_up() {
    let (_dir, reg) = temp_registry();
    let root = director_record("root".into());
    let lead = lead_for(&root);
    reg.insert_scheduled_agent_with_workspace(&root, None, None, None, true, (None, &[]))
        .unwrap();
    reg.insert_agent(&lead).unwrap();
    reg.insert_launch(&root.id, 1).unwrap();
    reg.set_launch_exit(&root.id, 1, &json!({"code": 0}))
        .unwrap();
    reg.with(|c| {
        seed_project(c, &root, &lead)?;
        seed_director(c, &root, &lead)
    })
    .unwrap();
    let counts = || {
        reg.with(|c| {
            c.query_row(
                "SELECT (SELECT COUNT(*) FROM topic_submissions),
                (SELECT COUNT(*) FROM director_topic_submissions),
                (SELECT archived FROM director_topics)",
                [],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
        })
        .unwrap()
    };
    assert_eq!(counts(), (2, 1, false));
    assert_eq!(current(&reg, &root).len(), 4);
    let fresh = FreshParams {
        id: root.id.clone(),
        name: root.name.clone(),
        operation_id: crate::util::ulid(),
        expected: reg.conversation(&root.id).unwrap(),
    };
    let receipt = reg
        .rotate_conversation(
            &fresh,
            &root.session_ref,
            &SessionRef::Pi {
                session_file: "/unused/fresh.jsonl".into(),
            },
        )
        .unwrap();
    assert_eq!(counts(), (2, 1, false));
    assert!(current(&reg, &root).is_empty());
    let replacement = director_record("replacement".into());
    reg.replace_director(&root.id, &replacement, None, None)
        .unwrap();
    assert!(current(&reg, &replacement).is_empty());
    assert_eq!(counts(), (0, 1, true));
    assert_eq!(reg.fresh_receipt(&fresh).unwrap(), Some(receipt));
    reg.remove_agent(&root.id).unwrap();
    assert_eq!(
        reg.with(
            |c| c.query_row("SELECT COUNT(*) FROM director_topic_submissions", [], |r| r
                .get::<_, u32>(0))
        )
        .unwrap(),
        0
    );
}
