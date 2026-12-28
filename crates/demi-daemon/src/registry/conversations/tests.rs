use super::*;
use crate::registry::project_updates::tests::settle_complete_for_test;
use crate::{
    admission::{LaunchIntent, Prompt},
    daemon::test_support::{director_record, question, record, settle, temp_registry},
    util::ulid,
};
use demi_adapters::driver::{Settlement, TopicReplyWitness};
use demi_protocol::{
    authority::TakeParams,
    board::{BoardDraft, BoardPostParams, BoardThreadParams, BoardTopic},
    chat::{ChatBlockKey, ChatBlockKind, ChatStateParams},
    daemon::{Disposition, SendMode},
    delivery::TurnStatus,
    ids::Cursor,
    project::ProjectCreateParams,
    topics::*,
};

fn session(name: &str) -> SessionRef {
    SessionRef::Pi {
        session_file: format!("/unused/{name}.jsonl").into(),
    }
}

fn director(reg: &Registry) -> AgentRecord {
    let mut director = director_record("director".into());
    director.session_ref = session("original");
    reg.insert_scheduled_agent_with_workspace(&director, None, None, None, true, (None, &[]))
        .unwrap();
    director
}

fn child(reg: &Registry, director: &AgentRecord, name: &str) -> AgentRecord {
    let mut lead = record(name.into());
    lead.parent_id = Some(director.id.clone());
    lead.spec.parent_id.clone_from(&lead.parent_id);
    reg.insert_agent(&lead).unwrap();
    lead
}

fn params(reg: &Registry, director: &AgentRecord) -> FreshParams {
    FreshParams {
        id: director.id.clone(),
        name: director.name.clone(),
        operation_id: ulid(),
        expected: reg.conversation(&director.id).unwrap(),
    }
}

fn marker(reg: &Registry) -> String {
    reg.with(|c| {
        c.query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
    })
    .unwrap()
}

fn exited_launch(reg: &Registry, id: &AgentId, n: u32) {
    reg.insert_launch(id, n).unwrap();
    reg.set_launch_exit(id, n, &serde_json::json!({ "code": 0 }))
        .unwrap();
}

fn send_topic(
    reg: &Registry,
    director: &AgentRecord,
    p: DirectorTopicSendParams,
    launch: u32,
    seq: u64,
    suffix: &str,
) -> (ChatBlockKey, ChatBlockKey) {
    let (link, wire) = reg
        .begin_director_topic_send(p, launch, &director.session_ref)
        .unwrap();
    let opening_id = format!("opening-{suffix}");
    let reply = format!("reply-{suffix}");
    reg.record_topic_opening(
        &link,
        Cursor {
            launch,
            seq,
            idx: 0,
        },
        &opening_id,
        &wire,
    )
    .unwrap();
    reg.record_topic_send(
        &link,
        TopicSendState::Accepted {
            disposition: Disposition::Sent,
        },
    )
    .unwrap();
    reg.settle_with_topic(
        director,
        launch,
        seq + 1,
        Timestamp(seq + 1),
        Settlement {
            source_message_id: Some(reply.clone()),
            status: TurnStatus::Done,
            text: format!("answer {suffix}"),
            error: None,
            usage: None,
            report: None,
        },
        None,
        Some(&TopicReplyWitness {
            link,
            message_id: reply.clone(),
            opening_id: opening_id.clone(),
        }),
    )
    .unwrap();
    (
        ChatBlockKey {
            kind: ChatBlockKind::User,
            id: opening_id,
        },
        ChatBlockKey {
            kind: ChatBlockKind::Assistant,
            id: reply,
        },
    )
}

#[test]
fn rotation_preserves_identity_topics_verified_history_updates_and_receipts() {
    let (dir, reg) = temp_registry();
    let root = director(&reg);
    let lead = child(&reg, &root, "topic-lead");
    let private = child(&reg, &root, "private-lead");
    let take = TakeParams {
        director_id: root.id.clone(),
        lead_id: private.id.clone(),
        expected_revision: 0,
        operation_id: ulid(),
        expected_open_request_id: None,
    };
    let transfer = Transfer::TakeQuiet(&take);
    let (transfer_receipt, true) = reg.transfer_authority(&transfer, None).unwrap() else {
        panic!("not committed")
    };
    assert_eq!(marker(&reg), "3");
    let authority = reg.authority(&private.id).unwrap();
    let board = BoardPostParams {
        parent_id: root.id.clone(),
        client_key: "exact-post-key".into(),
        draft: BoardDraft::Root {
            topic: BoardTopic::Contract,
            title: "Retained contract".into(),
            body: "Same post".into(),
            mention_ids: vec![lead.id.clone()],
        },
    };
    let board_receipt = reg.boards_post(Some(&root.id), board.clone()).unwrap();
    let thread = BoardThreadParams {
        parent_id: root.id.clone(),
        thread_id: board_receipt.thread_id.clone(),
        after: None,
        limit: None,
    };
    let board_page = reg.boards_thread(Some(&lead.id), thread.clone()).unwrap();
    reg.remember_repo(&root.id, Path::new("/an/exact/repo"))
        .unwrap();
    reg.set_lifecycle(&lead.id, &Lifecycle::Running).unwrap();
    reg.insert_launch(&lead.id, 1).unwrap();
    settle_complete_for_test(&reg, &lead, 3, "acknowledged progress");
    let updates = ProjectUpdatesParams {
        director_id: root.id.clone(),
    };
    let item = reg.project_updates(updates.clone()).unwrap().remove(0);
    reg.acknowledge_updates(AckUpdatesParams {
        director_id: root.id.clone(),
        observed: vec![ObservedUpdate {
            lead_id: lead.id.clone(),
            delivery_id: item.latest,
        }],
    })
    .unwrap();
    settle_complete_for_test(&reg, &lead, 4, "new progress");
    let update_before = reg.project_updates(updates.clone()).unwrap();
    let child_question = question("child-request", &lead.id, 10);
    reg.open_request(&child_question, 1).unwrap();
    let requests = reg.pending_request_routes().unwrap();
    let list = DirectorTopicsParams {
        director_id: root.id.clone(),
    };
    let original_guard = reg.director_topics(list.clone()).unwrap().session_guard;
    let new_topic = |origin, text: &str| DirectorTopicSendParams {
        conversation_generation: None,
        director_id: root.id.clone(),
        topic_id: TopicId(ulid()),
        operation_id: ulid(),
        text: text.into(),
        create: Some(DirectorTopicStart {
            origin,
            session_guard: original_guard.clone(),
        }),
    };
    let project = new_topic(
        TopicOrigin::Project {
            lead_id: lead.id.clone(),
        },
        "old project prompt",
    );
    let legacy = new_topic(TopicOrigin::Director, "legacy director prompt");
    exited_launch(&reg, &root.id, 1);
    let (opening, reply) = send_topic(&reg, &root, project.clone(), 1, 2, "project");
    let (legacy_open, legacy_reply) = send_topic(&reg, &root, legacy.clone(), 1, 6, "legacy");
    reg.link_director_topic(DirectorTopicLinkParams {
        director_id: root.id.clone(),
        topic_id: legacy.topic_id.clone(),
        expected_lead_id: None,
        lead_id: Some(lead.id.clone()),
    })
    .unwrap();
    let list_before = reg.director_topics(list.clone()).unwrap();
    let unresolved = DirectorTopicSendParams {
        operation_id: ulid(),
        create: None,
        ..project.clone()
    };
    let (unresolved, old_wire) = reg
        .begin_director_topic_send(unresolved, 1, &root.session_ref)
        .unwrap();
    let history = |topic: &DirectorTopicSendParams| DirectorTopicHistoryParams {
        director_id: root.id.clone(),
        topic_id: topic.topic_id.clone(),
        before: None,
    };
    let project_before = reg.director_topic_history(history(&project)).unwrap();
    assert!(project_before.exchanges[1].reply.is_some());
    let legacy_before = reg.director_topic_history(history(&legacy)).unwrap();
    assert!(legacy_before.exchanges[0].reply.is_some());
    let old_keys = ChatStateParams {
        id: root.id.clone(),
        keys: vec![opening, reply, legacy_open, legacy_reply],
    };
    assert_eq!(reg.chat_state_v2(&old_keys).unwrap().topic_links.len(), 4);
    reg.set_usage(
        &root.id,
        &UsageSnapshot {
            input: 2,
            output: 3,
            cache_read: 4,
            cache_write: 5,
            cost_usd: None,
            context: None,
            model: None,
            at: Timestamp(12),
        },
    )
    .unwrap();
    reg.set_reported(
        &root.id,
        Reported {
            model: Some("reported-only".into()),
            thinking: None,
        },
    );
    reg.set_last_status_before_interrupt(&root.id, Some(RunStatus::Thinking))
        .unwrap();

    let routes = reg.pending_deliveries().unwrap();
    let first = params(&reg, &root);
    assert_eq!(
        first.expected,
        Conversation {
            generation: 0,
            first_launch: 1,
            launch: 1,
            turn: 2
        }
    );
    reg.check_fresh(&first, &root.session_ref).unwrap();
    let first_result = reg
        .rotate_conversation(&first, &root.session_ref, &session("next"))
        .unwrap();
    assert_eq!(first_result.generation, 1);
    assert_eq!(marker(&reg), "6");
    let next = reg.primary_director().unwrap().unwrap();
    assert_eq!(next.id, root.id);
    assert_eq!(next.name, root.name);
    assert_eq!(next.spec, root.spec);
    assert_eq!(next.created_at, root.created_at);
    assert_eq!(next.session_ref, session("next"));
    assert_eq!(next.run_status, RunStatus::Idle);
    assert_eq!(next.lifecycle, Lifecycle::Parked { auto: None });
    assert!(next.last_status_before_interrupt.is_none() && next.usage.is_none());
    assert_eq!(reg.reported_model(&root.id), None);
    assert_eq!(
        reg.admission_repo(&root.id).unwrap(),
        Some(PathBuf::from("/an/exact/repo"))
    );
    assert_eq!(
        reg.conversation(&root.id).unwrap(),
        Conversation {
            generation: 1,
            first_launch: 2,
            launch: 1,
            turn: 2
        }
    );
    assert_eq!(reg.pending_deliveries().unwrap(), routes);
    assert_eq!(reg.pending_request_routes().unwrap(), requests);
    assert_eq!(reg.authority(&private.id).unwrap(), authority);
    assert_eq!(reg.project_updates(updates.clone()).unwrap(), update_before);
    let current = reg.director_topics(list.clone()).unwrap();
    assert_eq!(current.topics, list_before.topics);
    assert_ne!(current.session_guard, original_guard);
    assert!(reg.chat_state_v2(&old_keys).unwrap().topic_links.is_empty());
    assert!(reg.check_director_topic_send(&project).is_err());
    assert!(
        reg.record_topic_send(
            &unresolved,
            TopicSendState::Accepted {
                disposition: Disposition::Sent
            }
        )
        .is_err()
    );
    reg.record_topic_opening(
        &unresolved,
        Cursor {
            launch: 1,
            seq: 9,
            idx: 0,
        },
        "stale-open",
        &old_wire,
    )
    .unwrap();
    assert_eq!(
        reg.director_topic_history(history(&project)).unwrap(),
        project_before
    );

    exited_launch(&reg, &root.id, 2);
    let new = DirectorTopicSendParams {
        operation_id: ulid(),
        text: "new project prompt".into(),
        create: None,
        ..project.clone()
    };
    let (new_open, new_reply) = send_topic(&reg, &next, new, 2, 2, "current");
    let current_links = reg
        .chat_state_v2(&ChatStateParams {
            id: root.id.clone(),
            keys: vec![new_open, new_reply],
        })
        .unwrap();
    assert_eq!(current_links.topic_links.len(), 2);
    let updated = reg.director_topic_history(history(&project)).unwrap();
    assert_eq!(updated.exchanges[0].reply.as_ref().unwrap().turn, 3);
    assert_eq!(
        updated.exchanges[0].reply.as_ref().unwrap().source.session,
        next.session_ref
    );
    assert_eq!(&updated.exchanges[1..], &project_before.exchanges);

    let second = params(&reg, &next);
    reg.rotate_conversation(&second, &next.session_ref, &session("third"))
        .unwrap();
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert_eq!(
        reg.conversation(&root.id).unwrap(),
        Conversation {
            generation: 2,
            first_launch: 3,
            launch: 2,
            turn: 3
        }
    );
    assert_eq!(
        reg.archives(&root.id, None, 1).unwrap(),
        [Archive {
            generation: 1,
            session: next.session_ref
        }]
    );
    assert_eq!(
        reg.archives(&root.id, Some(1), 1).unwrap(),
        [Archive {
            generation: 0,
            session: root.session_ref.clone()
        }]
    );
    assert!(reg.archives(&root.id, Some(0), 1).unwrap().is_empty());
    assert!(reg.archives(&root.id, Some(3), 1).is_err());
    let ranges = reg
        .with(|c| {
            c.prepare(
                "SELECT first_launch,last_launch FROM conversation_rotations ORDER BY generation",
            )?
            .query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    assert_eq!(ranges, [(1, 1), (2, 2)]);
    assert_eq!(reg.fresh_receipt(&first).unwrap(), Some(first_result));
    assert_eq!(
        reg.director_topic_history(history(&project)).unwrap(),
        updated
    );
    assert_eq!(
        reg.director_topic_history(history(&legacy)).unwrap(),
        legacy_before
    );
    assert_eq!(reg.authority(&private.id).unwrap(), authority);
    assert_eq!(
        reg.transfer_authority(&transfer, None).unwrap(),
        (transfer_receipt, false)
    );
    assert_eq!(
        reg.boards_post(Some(&root.id), board).unwrap(),
        board_receipt
    );
    assert_eq!(
        reg.boards_thread(Some(&lead.id), thread).unwrap(),
        board_page
    );
    assert_eq!(reg.project_updates(updates).unwrap(), update_before);
}

fn prompt() -> Prompt {
    Prompt {
        files: None,
        text: "must not lose this".into(),
        mode: SendMode::Auto,
        origin: Origin::Human,
    }
}

#[test]
fn guarded_before_shutdown_and_again_at_commit() {
    let (_dir, reg) = temp_registry();
    let root = director(&reg);
    let intent = LaunchIntent {
        prompt: Some(prompt()),
        followups: Vec::new(),
    };
    let p = params(&reg, &root);
    let blocked = || {
        assert!(reg.check_fresh(&p, &root.session_ref).is_err());
        assert!(
            reg.rotate_conversation(&p, &root.session_ref, &session("new"))
                .is_err()
        );
        assert_eq!(marker(&reg), "2");
        assert!(reg.archives(&root.id, None, 8).unwrap().is_empty());
        assert!(reg.fresh_receipt(&p).unwrap().is_none());
        assert_eq!(
            reg.require_agent(&p.id).unwrap().session_ref,
            root.session_ref
        );
    };
    // A durable admission is not made safe by a parked lifecycle.
    reg.schedule(&root.id, None, Some(&intent), false).unwrap();
    reg.set_lifecycle(&root.id, &root.lifecycle).unwrap();
    reg.set_status(&root.id, RunStatus::Idle).unwrap();
    blocked();
    assert_eq!(reg.queue().unwrap().len(), 1);
    reg.clear_admission(&root.id, &root.lifecycle).unwrap();
    reg.set_held_prompts(&root.id, &[prompt()]).unwrap();
    blocked();
    assert_eq!(reg.held_prompts(&root.id).unwrap()[0].text, prompt().text);
    reg.set_held_prompts(&root.id, &[]).unwrap();
    reg.set_live_compaction_queue(&root.id, &[prompt()]);
    blocked();
    reg.set_live_compaction_queue(&root.id, &[]);
    reg.apply_live_event(
        &root.id,
        &AgentEvent::Queue(vec![QueuedMessage {
            text: prompt().text,
            follow_up: true,
            origin: Some(Origin::Human),
        }]),
    );
    blocked();
    reg.apply_live_event(&root.id, &AgentEvent::Queue(vec![]));
    assert!(reg.begin_panel_intent(&root.id, 0, "panel").unwrap());
    blocked();
    reg.finish_panel_intent(&root.id, 0, "panel").unwrap();
    reg.set_lifecycle(&root.id, &Lifecycle::Running).unwrap();
    reg.set_stop_intent(&root.id, Some(StopMode::Park)).unwrap();
    blocked();
    reg.set_stop_intent(&root.id, None).unwrap();
    reg.set_lifecycle(&root.id, &root.lifecycle).unwrap();
    let request = question("root-request", &root.id, 10);
    reg.open_request(&request, 1).unwrap();
    blocked();
    assert!(reg.claim_request_answer(&request.id).unwrap());
    blocked();
    reg.close_request(&request.id, CloseOutcome::Cancelled)
        .unwrap();
    for state in ["queued", "attempting"] {
        reg.exec("INSERT INTO project_answer_notes(operation_id,lead_id,director_id,revision,note,note_state)
             VALUES ('answer','lead',?1,1,'answer note',?2)", params![root.id.0,state]).unwrap();
        blocked();
        reg.exec("DELETE FROM project_answer_notes", []).unwrap();
    }
    let lease: crate::attach::Lease = serde_json::from_value(serde_json::json!({
        "status":{"leaseId":"lease","state":"releasing","zmxSession":"none","startedAt":1},
        "exit":"/unused/lease","force":false,
    }))
    .unwrap();
    reg.save_lease(&root.id, &lease).unwrap();
    blocked();
    reg.exec("DELETE FROM attach_leases", []).unwrap();
    reg.set_lifecycle(&root.id, &Lifecycle::Running).unwrap();
    reg.check_fresh(&p, &root.session_ref).unwrap();
    assert!(
        reg.rotate_conversation(&p, &root.session_ref, &session("new"))
            .is_err()
    );
    reg.set_status(&root.id, RunStatus::Compacting).unwrap();
    blocked();
    reg.set_status(&root.id, RunStatus::Idle).unwrap();
    reg.set_lifecycle(&root.id, &root.lifecycle).unwrap();
    reg.rotate_conversation(&p, &root.session_ref, &session("new"))
        .unwrap();
}

#[test]
fn stale_dormant_status_and_stop_intent_do_not_override_writer_proof() {
    for lifecycle in [
        Lifecycle::Parked { auto: None },
        Lifecycle::Interrupted { reason: None },
        Lifecycle::Stopped(StopReason::RateLimited { resets_at: None }),
    ] {
        let (_dir, reg) = temp_registry();
        let root = director(&reg);
        reg.set_lifecycle(&root.id, &lifecycle).unwrap();
        reg.set_status(&root.id, RunStatus::Thinking).unwrap();
        reg.set_stop_intent(&root.id, Some(StopMode::Park)).unwrap();
        let p = params(&reg, &root);
        reg.set_held_prompts(&root.id, &[prompt()]).unwrap();
        assert!(reg.check_fresh(&p, &root.session_ref).is_err());
        assert!(
            reg.rotate_conversation(&p, &root.session_ref, &session("new"))
                .is_err()
        );
        reg.set_held_prompts(&root.id, &[]).unwrap();
        reg.check_fresh(&p, &root.session_ref).unwrap();
        // At this seam the actor has already proved the writer absent.
        reg.rotate_conversation(&p, &root.session_ref, &session("new"))
            .unwrap();
        let rec = reg.require_agent(&root.id).unwrap();
        assert_eq!(rec.lifecycle, Lifecycle::Parked { auto: None });
        assert_eq!(rec.run_status, RunStatus::Idle);
        assert!(rec.stop_intent.is_none());
    }
}

#[test]
fn rollback_and_reopen_from_registry_two_through_five() {
    for old in ["2", "3", "4", "5"] {
        let (dir, reg) = temp_registry();
        let root = director(&reg);
        reg.exec("UPDATE meta SET value=?1 WHERE key='schema_version'", [old])
            .unwrap();
        drop(reg);
        let path = dir.path().join("demi.db");
        let reg = Registry::open(&path).unwrap();
        let p = params(&reg, &root);
        assert_eq!(
            p.expected,
            Conversation {
                generation: 0,
                first_launch: 1,
                launch: 0,
                turn: 0
            }
        );
        assert_eq!(marker(&reg), old);
        reg.with(|c| {
            c.execute_batch(
                "CREATE TEMP TRIGGER break_rotation BEFORE UPDATE OF session_ref ON agents
             BEGIN SELECT RAISE(ABORT,'test rotation failure'); END;",
            )
        })
        .unwrap();
        assert!(
            reg.rotate_conversation(&p, &root.session_ref, &session("new"))
                .unwrap_err()
                .contains("test rotation failure")
        );
        assert_eq!(marker(&reg), old);
        assert!(reg.fresh_receipt(&p).unwrap().is_none());
        assert_eq!(reg.conversation(&root.id).unwrap(), p.expected);
        reg.with(|c| check_schema(c, false).map_err(|_| rusqlite::Error::InvalidQuery))
            .unwrap();
        assert_eq!(
            reg.require_agent(&root.id).unwrap().session_ref,
            root.session_ref
        );
        drop(reg);
        let reg = Registry::open(&path).unwrap();
        let receipt = reg
            .rotate_conversation(&p, &root.session_ref, &session("new"))
            .unwrap();
        assert_eq!(marker(&reg), "6");
        drop(reg);
        let reg = Registry::open(&path).unwrap();
        assert_eq!(reg.fresh_receipt(&p).unwrap(), Some(receipt));
        assert_eq!(
            reg.archives(&root.id, None, 8).unwrap(),
            [Archive {
                generation: 0,
                session: root.session_ref
            }]
        );
        assert_eq!(
            reg.conversation(&root.id).unwrap(),
            Conversation {
                generation: 1,
                first_launch: 1,
                launch: 0,
                turn: 0
            }
        );
    }
}

#[test]
fn later_project_launch_options_cannot_downgrade_rotation_fence() {
    let (dir, reg) = temp_registry();
    let root = director(&reg);
    let new = session("new");
    let create = |lead: &str| {
        let mut member = record(lead.into());
        member.parent_id = Some(root.id.clone());
        member.spec.parent_id.clone_from(&member.parent_id);
        member.lifecycle = Lifecycle::Queued;
        member.run_status = RunStatus::Starting;
        let p = ProjectCreateParams {
            director_id: root.id.clone(),
            operation_id: ulid(),
            text: format!("project {lead}"),
            files: None,
            model: Some("provider/model".into()),
            thinking: Some("high".into()),
            repository: None,
            mcp: None,
        };
        let intent = LaunchIntent {
            prompt: Some(Prompt {
                text: p.text.clone(),
                ..prompt()
            }),
            followups: Vec::new(),
        };
        (member, p, intent)
    };
    let (mut early, early_params, early_intent) = create("early");
    let (earlier_receipt, true) = reg
        .insert_lightweight_project(&early_params, &mut early, &early_intent, None, None)
        .unwrap()
    else {
        panic!("not committed")
    };
    assert_eq!(marker(&reg), "5");
    let p = params(&reg, &root);
    reg.rotate_conversation(&p, &root.session_ref, &new)
        .unwrap();
    let (mut late, late_params, late_intent) = create("late");
    reg.insert_lightweight_project(&late_params, &mut late, &late_intent, None, None)
        .unwrap();
    assert_eq!(marker(&reg), "6");
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    let (mut retry, _, _) = create("must-not-reinsert");
    assert_eq!(
        reg.insert_lightweight_project(&early_params, &mut retry, &early_intent, None, None)
            .unwrap(),
        (earlier_receipt, false)
    );
    assert!(reg.authority(&early.id).unwrap().is_some());
    assert!(reg.agent(&retry.id).unwrap().is_none());
    assert!(reg.fresh_receipt(&p).unwrap().is_some());
}

#[test]
fn binding_and_rotation_fences_compose_in_either_order() {
    use crate::workspace::{BoardStore, ProjectRepository};
    for binding_first in [true, false] {
        let (dir, mut reg) = temp_registry();
        let db = dir.path().join("demi.db");
        let root = director(&reg);
        let replacement = session("rotated");
        let fresh = params(&reg, &root);
        if !binding_first {
            reg.rotate_conversation(&fresh, &root.session_ref, &replacement)
                .unwrap();
            assert_eq!(marker(&reg), SCHEMA_VERSION);
        }
        let mut lead = record("bound".into());
        lead.parent_id = Some(root.id.clone());
        lead.spec.parent_id.clone_from(&lead.parent_id);
        lead.lifecycle = Lifecycle::Queued;
        let create = ProjectCreateParams {
            files: None,
            director_id: root.id.clone(),
            operation_id: ulid(),
            text: "  Keep the exact opening  \n".into(),
            model: None,
            thinking: None,
            repository: Some("/alias checkout".into()),
            mcp: None,
        };
        let intent = LaunchIntent {
            prompt: Some(Prompt {
                text: create.text.clone(),
                ..prompt()
            }),
            followups: Vec::new(),
        };
        let repo = ProjectRepository {
            source: "/real checkout".into(),
            store: BoardStore {
                root: "/owner checkout".into(),
                device: 42,
                inode: 101,
            },
        };
        let expected_before = marker(&reg);
        assert!(
            reg.insert_lightweight_project(&create, &mut lead, &intent, None, None)
                .is_err()
        );
        assert_eq!(marker(&reg), expected_before);
        assert!(reg.queue().unwrap().is_empty());
        let (receipt, inserted) = reg
            .insert_lightweight_project(&create, &mut lead, &intent, None, Some(&repo))
            .unwrap();
        assert!(inserted);
        assert_eq!(
            reg.queue().unwrap()[0].2.prompt.as_ref().unwrap().text,
            create.text
        );
        assert_eq!(
            reg.project_repository(&lead.id).unwrap(),
            Some(repo.clone())
        );
        assert_eq!(marker(&reg), if binding_first { "7" } else { "8" });
        drop(reg);
        reg = Registry::open(&db).unwrap();
        if binding_first {
            assert!(reg.fresh_receipt(&fresh).unwrap().is_none());
            reg.rotate_conversation(&fresh, &root.session_ref, &replacement)
                .unwrap();
        }
        let mut unbound = record("unbound after binding".into());
        unbound.parent_id = Some(root.id.clone());
        unbound.spec.parent_id.clone_from(&unbound.parent_id);
        unbound.lifecycle = Lifecycle::Queued;
        let options_only = ProjectCreateParams {
            operation_id: ulid(),
            repository: None,
            model: Some("provider/model".into()),
            ..create.clone()
        };
        reg.insert_lightweight_project(&options_only, &mut unbound, &intent, None, None)
            .unwrap();
        assert_eq!(marker(&reg), "8");
        drop(reg);
        let reg = Registry::open(&db).unwrap();
        assert!(reg.fresh_receipt(&fresh).unwrap().is_some());
        assert_eq!(reg.conversation(&root.id).unwrap().generation, 1);
        assert_eq!(
            reg.project_repository(&lead.id).unwrap(),
            Some(repo.clone())
        );
        reg.remove_agent(&lead.id).unwrap();
        assert_eq!(reg.project_repository(&lead.id).unwrap(), None);
        assert_eq!(
            reg.replayed_lightweight_create(&create).unwrap(),
            Some(receipt)
        );
        for changed in [None, Some(repo.source.clone())] {
            let retry = ProjectCreateParams {
                repository: changed,
                ..create.clone()
            };
            assert!(
                matches!(reg.replayed_lightweight_create(&retry), Err(TxError::Refused(s)) if s.contains("different intent"))
            );
        }
        assert_eq!(
            marker(&reg),
            "8",
            "removing the lead cannot retire the downgrade fence"
        );
        reg.exec("DROP TABLE lightweight_create_repositories", [])
            .unwrap();
        drop(reg);
        assert!(
            matches!(Registry::open(&db), Err(s) if s.contains("missing project repository ledger"))
        );
    }
}

#[test]
fn validates_name_every_fence_and_exact_duplicate_after_rename() {
    let (_dir, reg) = temp_registry();
    let root = director(&reg);
    let worker = child(&reg, &root, "worker");
    let peer = director_record("peer".into());
    reg.insert_agent(&peer).unwrap();
    let expected = params(&reg, &root);
    let new = session("new");
    let stale = FreshParams {
        name: "Different director".into(),
        ..expected.clone()
    };
    assert!(
        reg.rotate_conversation(&stale, &root.session_ref, &new)
            .is_err()
    );
    assert!(
        reg.rotate_conversation(&params(&reg, &worker), &worker.session_ref, &new)
            .is_err()
    );
    let bad = FreshParams {
        operation_id: "0000000000000000000000000z".into(),
        ..expected.clone()
    };
    assert!(reg.fresh_receipt(&bad).is_err());
    assert!(
        reg.rotate_conversation(&bad, &root.session_ref, &new)
            .is_err()
    );
    assert!(
        reg.rotate_conversation(&expected, &session("stale-old-reference"), &new)
            .is_err()
    );
    assert!(
        reg.rotate_conversation(&expected, &root.session_ref, &peer.session_ref)
            .is_err()
    );
    exited_launch(&reg, &root.id, 1);
    assert!(reg.check_fresh(&expected, &root.session_ref).is_err());
    let unsettled = params(&reg, &root);
    settle(&reg, &root, 1, TurnStatus::Done, "newly settled");
    assert!(reg.check_fresh(&unsettled, &root.session_ref).is_err());
    let current = params(&reg, &root);
    let result = reg
        .rotate_conversation(&current, &root.session_ref, &new)
        .unwrap();
    let stale = FreshParams {
        operation_id: ulid(),
        ..current.clone()
    };
    assert!(
        reg.rotate_conversation(&stale, &new, &session("stale-generation"))
            .is_err()
    );
    reg.configure_director_name(Some("renamed")).unwrap();
    assert_eq!(reg.fresh_receipt(&current).unwrap(), Some(result.clone()));
    assert_eq!(
        reg.rotate_conversation(&current, &root.session_ref, &session("not-used"))
            .unwrap(),
        result
    );
    for different in [
        FreshParams {
            name: "renamed".into(),
            ..current.clone()
        },
        FreshParams {
            id: peer.id,
            ..current.clone()
        },
        FreshParams {
            expected: reg.conversation(&root.id).unwrap(),
            ..current.clone()
        },
    ] {
        assert!(reg.fresh_receipt(&different).is_err());
    }
    let new_fence = params(&reg, &reg.require_agent(&root.id).unwrap());
    assert!(
        reg.rotate_conversation(&new_fence, &new, &root.session_ref)
            .is_err()
    );
    assert_eq!(reg.archives(&root.id, None, 8).unwrap().len(), 1);
}

#[test]
fn corrupt_markers_and_archives_fail_closed() {
    for damage in [
        "DROP TABLE conversation_rotations",
        "DROP TRIGGER retire_project_topics_v6",
        "DROP TABLE lightweight_create_options",
        "DROP TABLE topic_submissions",
        "UPDATE meta SET value='5' WHERE key='schema_version'",
        "DELETE FROM conversation_rotations WHERE generation=0",
        "UPDATE conversation_rotations SET successor='bad link' WHERE generation=0",
    ] {
        let (dir, reg) = temp_registry();
        let root = director(&reg);
        reg.rotate_conversation(&params(&reg, &root), &root.session_ref, &session("new"))
            .unwrap();
        let new = reg.require_agent(&root.id).unwrap();
        reg.rotate_conversation(&params(&reg, &new), &new.session_ref, &session("latest"))
            .unwrap();
        reg.with(|c| c.execute_batch(damage)).unwrap();
        drop(reg);
        let path = dir.path().join("demi.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        drop(conn);
        assert!(
            Registry::open(&path)
                .err()
                .unwrap()
                .contains("incompatible registry")
        );
        let conn = Connection::open(&path).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "delete"
        );
    }
    let (_dir, reg) = temp_registry();
    let root = director(&reg);
    let p = params(&reg, &root);
    reg.rotate_conversation(&p, &root.session_ref, &session("new"))
        .unwrap();
    reg.exec("DELETE FROM conversation_rotations", []).unwrap();
    assert!(reg.conversation(&root.id).is_err());
    assert!(reg.archives(&root.id, None, 8).is_err());
}

#[test]
fn replacement_after_rotation_still_retires_the_lane_not_the_archive() {
    let (_dir, reg) = temp_registry();
    let root = director(&reg);
    let lead = child(&reg, &root, "lead");
    let scope = TopicScope {
        director_id: root.id.clone(),
        lead_id: lead.id.clone(),
    };
    reg.create_topic(TopicCreateParams {
        scope: scope.clone(),
        title: "Retired lane".into(),
    })
    .unwrap();
    let p = params(&reg, &root);
    let proof = reg
        .rotate_conversation(&p, &root.session_ref, &session("new"))
        .unwrap();
    assert_eq!(reg.project_topics(scope).unwrap().len(), 1);
    let replacement = director_record("replacement".into());
    assert_eq!(
        reg.replace_director(&root.id, &replacement, None, None)
            .unwrap(),
        std::slice::from_ref(&lead.id)
    );
    assert_eq!(reg.fresh_receipt(&p).unwrap(), Some(proof));
    assert_eq!(reg.conversation(&root.id).unwrap().generation, 1);
    assert_eq!(
        reg.archives(&root.id, None, 8).unwrap(),
        [Archive {
            generation: 0,
            session: root.session_ref
        }]
    );
    assert!(reg.archives(&replacement.id, None, 8).unwrap().is_empty());
    assert_eq!(
        reg.project_topics(TopicScope {
            director_id: replacement.id,
            lead_id: lead.id
        })
        .unwrap(),
        []
    );
    assert!(
        reg.with(
            |c| c.query_row("SELECT NOT EXISTS(SELECT 1 FROM project_topics)", [], |r| r
                .get::<_, bool>(0))
        )
        .unwrap()
    );
}
