use std::{path::Path, sync::Arc, time::Duration};

use demi_core::{
    AgentState, EffectClass, InvocationIntent, Provider, ProviderFailure, ProviderProgress,
    ProviderProgressKind, ProviderResponse, ProviderSelection, ProviderUsage, RootPolicy, Runtime,
    RuntimeConfig, Store, TurnOutcome, TurnResult, Work,
    client::{
        Client, ClientCommand as Command, Cursor, EventEnvelope, EventOrigin, MAX_EVENT_BATCH,
        ModelControl, ProgressUpdate,
    },
};
use tokio::{
    sync::{Barrier, Semaphore, broadcast},
    time::{sleep, timeout},
};

async fn root(owner: &Client, key: &str) -> String {
    owner
        .submit(key, Command::CreateRoot { name: key.into() })
        .await
        .unwrap()
        .agent_id
}

fn send(target: &str, text: &str) -> Command {
    Command::Send {
        target_id: target.into(),
        text: text.into(),
    }
}

async fn all(client: &Client, mut cursor: Cursor, limit: usize) -> Vec<EventEnvelope> {
    let mut events = Vec::new();
    loop {
        let batch = client.replay(cursor, limit).await.unwrap();
        assert_eq!(batch.retention_floor, Cursor(0));
        assert!(batch.events.len() <= limit);
        assert!(batch.cursor >= cursor);
        assert!(
            batch
                .events
                .iter()
                .all(|event| event.schema_version == 1 && event.cursor > cursor)
        );
        cursor = batch.cursor;
        events.extend(batch.events);
        if !batch.has_more {
            return events;
        }
    }
}

#[tokio::test]
async fn scoped_capabilities_authorize_every_read_and_mutation_without_actor_forgery() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let b = root(&owner, "b").await;
    let client = owner.for_root(&a).await.unwrap();
    let child = client
        .submit(
            "child",
            Command::Spawn {
                parent_id: a.clone(),
                name: "child".into(),
                prompt: "scope marker".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    assert_eq!(client.agents().await.unwrap().len(), 2);
    assert_eq!(client.snapshot(&child).await.unwrap().agents.len(), 2);
    assert_eq!(owner.agents().await.unwrap().len(), 3);
    assert!(client.for_root(&b).await.is_err());
    assert!(owner.for_root(&child).await.is_err());
    assert!(client.snapshot(&b).await.is_err());
    assert!(client.search(&b, "", 0).await.is_err());
    assert!(client.search(&child, "scope", 10).await.is_err());
    assert_eq!(client.search(&a, "scope", 10).await.unwrap().len(), 1);
    let before = owner.replay(Cursor(0), MAX_EVENT_BATCH).await.unwrap().head;
    for command in [
        Command::CreateRoot { name: "bad".into() },
        Command::Spawn {
            parent_id: b.clone(),
            name: "bad".into(),
            prompt: "bad".into(),
        },
        send(&b, "bad"),
        Command::Steer {
            target_id: b.clone(),
            text: "bad".into(),
        },
        Command::Cancel {
            target_id: b.clone(),
        },
        Command::Retry {
            target_id: b.clone(),
        },
        Command::SubmitTask {
            root_id: b.clone(),
            text: "bad".into(),
            kind: demi_core::TaskKind::Coding,
            fanout: 0,
        },
    ] {
        assert!(client.submit("denied", command).await.is_err());
    }
    assert_eq!(
        owner.replay(before, 1).await.unwrap().events.len(),
        0,
        "scope denials must not emit into another root"
    );
    assert!(
        serde_json::from_str::<Command>(&format!(
            r#"{{"type":"send","target_id":"{child}","source_id":"{b}","text":"forged"}}"#
        ))
        .is_err()
    );
    let events = all(&client, Cursor(0), 1).await;
    assert!(
        events
            .iter()
            .all(|e| e.agent_id == a || e.agent_id == child)
    );
    assert!(
        events
            .iter()
            .any(|e| e.origin == EventOrigin::RecordedCommand)
    );
    assert_eq!(db.snapshot(&b).await.unwrap().agent.state, AgentState::Idle);
}

#[tokio::test]
async fn paged_search_enforces_client_scope_and_strict_queries_with_stable_watermarks() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let b = root(&owner, "b").await;
    let client = owner.for_root(&a).await.unwrap();
    let child = client
        .submit(
            "child",
            Command::Spawn {
                parent_id: a.clone(),
                name: "child".into(),
                prompt: "café child".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    for n in 0..3 {
        client
            .submit(&format!("send-{n}"), send(&a, "café root"))
            .await
            .unwrap();
    }
    owner
        .submit("other", send(&b, "café private"))
        .await
        .unwrap();
    let request = |root: &str, query: &str| demi_core::context::SearchRequest {
        root_id: root.into(),
        agent_id: None,
        query: query.into(),
        after: 0,
        through: None,
        limit: 2,
    };
    let first = client.search_page(request(&a, "café")).await.unwrap();
    assert_eq!(first.hits.len(), 2);
    client.submit("late", send(&a, "café late")).await.unwrap();
    let mut next = request(&a, "café");
    next.after = first.next_after.unwrap();
    next.through = Some(first.through);
    let second = client.search_page(next).await.unwrap();
    assert_eq!(second.through, first.through);
    assert!(second.next_after.is_none());
    let hits: Vec<_> = first.hits.iter().chain(&second.hits).collect();
    assert_eq!(hits.len(), 4);
    assert!(hits.windows(2).all(|w| w[0].message_id < w[1].message_id));
    assert!(hits.iter().all(|h| h.agent_id == a || h.agent_id == child));
    assert!(hits.iter().all(|h| h.message_id <= first.through));
    let mut only_child = request(&a, "café");
    only_child.agent_id = Some(child.clone());
    assert_eq!(
        client
            .search_page(only_child.clone())
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
    only_child.agent_id = Some(b.clone());
    let before = owner.snapshot(&a).await.unwrap().cursor;
    assert!(client.search_page(only_child).await.is_err());
    for query in ["café", "", "   ", "!!!"] {
        assert!(client.search_page(request(&b, query)).await.is_err());
        for invalid_root in [&child, "missing-root"] {
            assert!(
                owner
                    .search_page(request(invalid_root, query))
                    .await
                    .is_err()
            );
            // The trusted Store compatibility API still treats these scopes as empty.
            assert!(db.search(invalid_root, query, 10).await.unwrap().is_empty());
            assert!(db.search(invalid_root, query, 0).await.unwrap().is_empty());
        }
    }
    for invalid_limit in [0, 101] {
        let mut invalid = request(&a, "");
        invalid.limit = invalid_limit;
        assert!(client.search_page(invalid.clone()).await.is_err());
        invalid.root_id = b.clone();
        assert!(client.search_page(invalid).await.is_err());
    }
    assert!(client.search(&b, "", 0).await.is_err());
    assert!(
        client
            .search_page(request(&a, ""))
            .await
            .unwrap()
            .hits
            .is_empty()
    );
    assert!(
        client
            .search_page(request(&a, &"é".repeat(257)))
            .await
            .is_err()
    );
    let mut invalid_cursor = request(&a, "");
    invalid_cursor.after = -1;
    assert!(client.search_page(invalid_cursor).await.is_err());
    assert!(owner.replay(before, 1).await.unwrap().events.is_empty());
}

#[tokio::test]
async fn competing_clients_share_stable_scoped_keys_and_transactional_quotas() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let b = root(&owner, "b").await;
    let one = owner.for_root(&a).await.unwrap();
    let two = owner.for_root(&a).await.unwrap();
    let command = Command::Spawn {
        parent_id: a.clone(),
        name: "one child".into(),
        prompt: "work".into(),
    };
    let (first, repeat) = tokio::join!(
        one.submit("stable", command.clone()),
        two.submit("stable", command)
    );
    let first = first.unwrap();
    let repeat = repeat.unwrap();
    assert_eq!(
        (first.agent_id.clone(), first.cursor),
        (repeat.agent_id, repeat.cursor)
    );
    assert_eq!(one.agents().await.unwrap().len(), 2);
    assert!(two.submit("stable", send(&a, "changed")).await.is_err());
    let other = owner.for_root(&b).await.unwrap();
    assert!(
        other
            .submit("stable", send(&b, "independent namespace"))
            .await
            .is_ok()
    );
    db.set_root_policy(
        &a,
        RootPolicy {
            max_agents: 3,
            max_depth: 2,
            max_pending_mail: 4,
            max_children: 1,
            max_child_turns: 1,
            max_parent_turns: 1,
            max_tool_rounds: 4,
        },
    )
    .await
    .unwrap();
    assert!(
        one.submit(
            "over-quota",
            Command::Spawn {
                parent_id: a.clone(),
                name: "two".into(),
                prompt: "work".into()
            }
        )
        .await
        .is_err()
    );
    // Acceptance is not completion: no provider was installed and the child is Ready.
    assert_eq!(
        one.snapshot(&first.agent_id)
            .await
            .unwrap()
            .snapshot
            .agent
            .state,
        AgentState::Ready
    );
}

#[tokio::test]
async fn atomic_snapshot_then_delayed_follow_races_writers_without_gaps_or_duplicates() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let client = owner.for_root(&a).await.unwrap();
    let gate = Arc::new(Barrier::new(2));
    let writer = {
        let gate = gate.clone();
        let client = client.clone();
        let a = a.clone();
        tokio::spawn(async move {
            gate.wait().await;
            for index in 0..80 {
                client
                    .submit(
                        &format!("send-{index}"),
                        send(&a, &format!("message {index}")),
                    )
                    .await
                    .unwrap();
                tokio::task::yield_now().await;
            }
        })
    };
    gate.wait().await;
    let view = client.snapshot(&a).await.unwrap();
    writer.await.unwrap(); // Every later event exists BEFORE follow is constructed.
    let expected = all(&client, view.cursor, MAX_EVENT_BATCH).await;
    assert!(!expected.is_empty());
    assert_eq!(
        view.snapshot.messages.len() + expected.iter().filter(|e| e.kind == "sent").count(),
        80
    );
    let mut follower = client.follow(view.cursor, 7).unwrap();
    let first = timeout(Duration::from_secs(2), follower.next_batch())
        .await
        .unwrap()
        .unwrap();
    assert!(first.has_more);
    let checkpoint = first.cursor;
    drop(follower); // Simulated disconnected consumer, no server queue to drain.
    let mut received = first.events;
    received.extend(all(&client, checkpoint, 7).await);
    assert_eq!(
        received.iter().map(|e| e.cursor).collect::<Vec<_>>(),
        expected.iter().map(|e| e.cursor).collect::<Vec<_>>()
    );
    let latest = client.snapshot(&a).await.unwrap();
    assert_eq!(latest.snapshot.messages.len(), 80);
    assert!(
        client
            .replay(latest.cursor, 7)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[tokio::test]
async fn scoped_replay_advances_over_invisible_traffic_without_false_pages_or_lost_writes() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let b = root(&owner, "b").await;
    let client = owner.for_root(&a).await.unwrap();
    let before = client.snapshot(&a).await.unwrap().cursor;
    owner
        .submit("other-traffic", send(&b, "invisible"))
        .await
        .unwrap();
    let hidden = client.replay(before, 1).await.unwrap();
    assert!(hidden.events.is_empty());
    assert!(!hidden.has_more);
    assert!(hidden.cursor > before);
    let accepted = client.submit("visible", send(&a, "visible")).await.unwrap();
    let visible = client.replay(hidden.cursor, 1).await.unwrap();
    assert_eq!(visible.events.len(), 1);
    assert_eq!(visible.events[0].cursor, accepted.cursor);
    assert!(!visible.has_more);
    // A later owner command during an active run must not be attributed to that run.
    let work = db.claim(&a).await.unwrap().unwrap();
    client
        .submit("queued-owner", send(&a, "queued"))
        .await
        .unwrap();
    let events = all(&client, visible.cursor, 1).await;
    assert_eq!(
        events
            .iter()
            .find(|e| e.kind == "claimed")
            .unwrap()
            .run_id
            .as_deref(),
        Some(work.run_id.as_str())
    );
    let sent = events.iter().find(|e| e.kind == "sent").unwrap();
    assert_eq!(sent.origin, EventOrigin::RecordedCommand);
    assert_eq!(sent.run_id, None);
}

#[tokio::test]
async fn idle_and_slow_followers_never_backpressure_writes_and_cancelled_reads_resume() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let client = owner.for_root(&a).await.unwrap();
    let cursor = client.snapshot(&a).await.unwrap().cursor;
    let mut waiting = client.follow(cursor, 3).unwrap();
    assert!(
        timeout(Duration::from_millis(15), waiting.next_batch())
            .await
            .is_err()
    );
    timeout(Duration::from_secs(3), async {
        for i in 0..60 {
            client
                .submit(&format!("key-{i}"), send(&a, "slow reader"))
                .await
                .unwrap();
        }
    })
    .await
    .unwrap();
    let batch = waiting.next_batch().await.unwrap();
    assert_eq!(batch.events.len(), 3);
    assert!(batch.has_more);
    assert_eq!(waiting.cursor(), batch.cursor);
    assert_eq!(all(&client, cursor, 3).await.len(), 60);
    for (after, limit) in [
        (Cursor(-1), 1),
        (Cursor(i64::MAX), 1),
        (cursor, 0),
        (cursor, MAX_EVENT_BATCH + 1),
    ] {
        assert!(client.replay(after, limit).await.is_err());
    }
    assert!(client.follow(cursor, 0).is_err());
}

async fn open(path: &Path) -> Store {
    timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(path).await {
                Ok(db) => return db,
                Err(error)
                    if error.chain().any(|cause| {
                        matches!(
                            cause.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        )
                    }) =>
                {
                    sleep(Duration::from_millis(5)).await
                }
                Err(error) => panic!("{error:#}"),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn keys_and_existing_event_envelopes_remain_stable_across_reopen_without_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.sqlite");
    let (a, receipt, old) = {
        let db = open(&path).await;
        let owner = db.local_client();
        let a = root(&owner, "legacy-root").await;
        // A pre-client trusted Store command gets a truthful recorded-command origin too.
        db.execute(
            "legacy-send",
            demi_core::Command::Send {
                target_id: a.clone(),
                source_id: None,
                text: "legacy".into(),
            },
        )
        .await
        .unwrap();
        let client = owner.for_root(&a).await.unwrap();
        let receipt = client
            .submit("stable", send(&a, "persisted"))
            .await
            .unwrap();
        let old = serde_json::to_value(all(&client, Cursor(0), 2).await).unwrap();
        (a, receipt, old)
    };
    let db = open(&path).await;
    let client = db.local_client().for_root(&a).await.unwrap();
    let repeat = client
        .submit("stable", send(&a, "persisted"))
        .await
        .unwrap();
    assert_eq!(repeat.cursor, receipt.cursor);
    assert_eq!(
        old,
        serde_json::to_value(all(&client, Cursor(0), 1).await).unwrap()
    );
    assert!(
        client
            .replay(receipt.cursor, 1)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    assert_eq!(
        client.snapshot(&a).await.unwrap().snapshot.messages.len(),
        2
    );
}

// Fake trusted runtime helper: typed proposal data still needs the genuine opaque
// run authority, started ledger invocation, and host-owned selection.
async fn control(db: &Store, actor: &str, call_id: &str, control: ModelControl) -> Work {
    let (work, authority) = db.claim_authorized(actor).await.unwrap().unwrap();
    let id = format!("invocation-{}", work.run_id);
    db.prepare_provider_invocation(
        InvocationIntent {
            id: id.clone(),
            run_id: work.run_id.clone(),
            agent_id: actor.into(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "1".into(),
            target: "fixture".into(),
            scope: work.agent.root_id.clone(),
            policy: "offline".into(),
            operation_fingerprint: work.run_id.clone(),
            recipient_key: None,
            retry_of: None,
        },
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "fixture".into(),
        }),
    )
    .await
    .unwrap();
    db.start_invocation(&id).await.unwrap();
    let response = ProviderResponse {
        text: "control".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![control.into_proposal(call_id.into()).unwrap()],
    };
    assert!(
        db.finish_authorized_provider_invocation(&authority, &id, "control", false, Some(response))
            .await
            .unwrap()
    );
    work
}

#[tokio::test]
async fn coding_batch_event_cannot_acquire_a_later_unrelated_control_origin() {
    // A same-task await result is an especially close false match: its operation,
    // child, epoch and attempt all match, but it was not the delivered batch wait.
    for ask_input in [true, false] {
        coding_batch_collision(ask_input).await;
    }
}

async fn coding_batch_collision(ask_input: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("batch-collision.sqlite");
    let (a, before) = {
        let db = open(&path).await;
        let owner = db.local_client();
        let a = root(&owner, "batch").await;
        let client = owner.for_root(&a).await.unwrap();
        client
            .submit(
                "coding",
                Command::SubmitTask {
                    root_id: a.clone(),
                    text: "offline delegated task".into(),
                    kind: demi_core::TaskKind::Coding,
                    fanout: 0,
                },
            )
            .await
            .unwrap();
        let child = client
            .agents()
            .await
            .unwrap()
            .into_iter()
            .find(|agent| agent.parent_id.is_some())
            .unwrap()
            .id;
        let work = db.claim(&child).await.unwrap().unwrap();
        assert!(db.finish(&work, "batch complete", false).await.unwrap());
        let events = all(&client, Cursor(0), 1).await;
        let delivered = events
            .iter()
            .find(|event| event.kind == "child_wait_delivered")
            .unwrap();
        assert_eq!(delivered.cursor, Cursor(7));
        assert_eq!(delivered.payload["call_id"], child);
        assert_eq!(delivered.origin, EventOrigin::Kernel);
        assert_eq!(delivered.run_id, None);
        let before = serde_json::to_vec(&events).unwrap();
        let later = control(
            &db,
            &a,
            &child,
            if ask_input {
                ModelControl::RequestInput {
                    question: "unrelated later input".into(),
                }
            } else {
                ModelControl::AwaitAgent {
                    child_id: child.clone(),
                    task_epoch: Some(1),
                    task_attempt: Some(1),
                }
            },
        )
        .await;
        let after = all(&client, Cursor(0), 2).await;
        let historical = after
            .iter()
            .find(|event| event.cursor == delivered.cursor)
            .unwrap();
        assert_eq!(historical.origin, EventOrigin::Kernel);
        assert_eq!(historical.run_id, None);
        assert_eq!(serde_json::to_vec(&after[..events.len()]).unwrap(), before);
        let dispatched = after
            .iter()
            .find(|event| event.kind == "control_dispatched")
            .unwrap();
        assert_eq!(dispatched.origin, EventOrigin::RecordedRun);
        assert_eq!(dispatched.run_id.as_deref(), Some(later.run_id.as_str()));
        if ask_input {
            let waiting = after
                .iter()
                .find(|event| event.kind == "waiting_input")
                .unwrap();
            assert_eq!(waiting.origin, EventOrigin::RecordedRun);
            assert_eq!(waiting.run_id, dispatched.run_id);
            client.submit("answer", send(&a, "answer")).await.unwrap();
            let answered = all(&client, dispatched.cursor, 2)
                .await
                .into_iter()
                .find(|event| event.kind == "input_answered")
                .unwrap();
            assert_eq!(answered.origin, EventOrigin::RecordedRun);
            assert_eq!(answered.run_id, dispatched.run_id);
        }
        (a, before)
    };
    let db = open(&path).await;
    let client = db.local_client().for_root(&a).await.unwrap();
    let original: Vec<EventEnvelope> = serde_json::from_slice(&before).unwrap();
    let reopened = all(&client, Cursor(0), 3).await;
    assert_eq!(
        serde_json::to_vec(&reopened[..original.len()]).unwrap(),
        before
    );
}

#[tokio::test]
async fn typed_model_wait_receive_and_wake_are_replayed_once_and_final_text_is_recoverable() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let client = owner.for_root(&a).await.unwrap();
    client.submit("task", send(&a, "delegate")).await.unwrap();
    control(
        &db,
        &a,
        "spawn",
        ModelControl::SpawnAgent {
            name: "child".into(),
            prompt: "work".into(),
        },
    )
    .await;
    let child = client
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|agent| agent.parent_id.is_some())
        .unwrap()
        .id;
    let run = control(
        &db,
        &a,
        "await",
        ModelControl::AwaitAgent {
            child_id: child.clone(),
            task_epoch: Some(1),
            task_attempt: Some(1),
        },
    )
    .await;
    let parked = client.snapshot(&a).await.unwrap();
    assert_eq!(parked.snapshot.agent.state, AgentState::WaitingChild);
    let work = db.claim(&child).await.unwrap().unwrap();
    assert!(
        db.finish(&work, "recoverable final message", false)
            .await
            .unwrap()
    );
    assert!(!db.finish(&work, "duplicate", false).await.unwrap());
    let events = all(&client, parked.cursor, 1).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "child_wait_delivered")
            .count(),
        1
    );
    let delivered = events
        .iter()
        .find(|e| e.kind == "child_wait_delivered")
        .unwrap();
    assert_eq!(delivered.origin, EventOrigin::RecordedRun);
    assert_eq!(delivered.run_id.as_deref(), Some(run.run_id.as_str()));
    let finished = events.iter().find(|e| e.kind == "finished").unwrap();
    assert_eq!(finished.run_id.as_deref(), Some(work.run_id.as_str()));
    assert_eq!(finished.origin, EventOrigin::RecordedRun);
    let parent = client.snapshot(&a).await.unwrap();
    assert_eq!(parent.snapshot.agent.state, AgentState::Ready);
    assert_eq!(
        parent
            .snapshot
            .messages
            .iter()
            .filter(|m| m.role == "tool_result" && m.content.contains("await"))
            .count(),
        1
    );
    assert!(
        client
            .snapshot(&child)
            .await
            .unwrap()
            .snapshot
            .messages
            .iter()
            .any(|m| m.role == "assistant" && m.content == "recoverable final message")
    );
    let logged = all(&client, Cursor(0), 3).await;
    let delegated = logged.iter().find(|e| e.kind == "delegated").unwrap();
    assert_eq!(delegated.origin, EventOrigin::RecordedRun);
    assert_eq!(
        delegated.run_id,
        logged
            .iter()
            .find(|e| e.kind == "control_dispatched" && e.payload["call_id"] == "spawn")
            .unwrap()
            .run_id
    );
    assert!(logged.iter().any(
        |e| e.kind == "control_dispatched" && e.run_id.as_deref() == Some(run.run_id.as_str())
    ));
}

#[tokio::test]
async fn typed_input_and_mail_keep_host_actor_routing_and_nontriggering_semantics() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let b = root(&owner, "b").await;
    let client = owner.for_root(&a).await.unwrap();
    client.submit("task", send(&a, "question")).await.unwrap();
    control(
        &db,
        &a,
        "ask",
        ModelControl::RequestInput {
            question: "Which?".into(),
        },
    )
    .await;
    assert_eq!(
        client.snapshot(&a).await.unwrap().snapshot.agent.state,
        AgentState::WaitingInput
    );
    let answer = client.submit("answer", send(&a, "this one")).await.unwrap();
    let repeat = client.submit("answer", send(&a, "this one")).await.unwrap();
    assert_eq!(answer.cursor, repeat.cursor);
    assert_eq!(
        all(&client, Cursor(0), 2)
            .await
            .iter()
            .filter(|e| e.kind == "input_answered")
            .count(),
        1
    );
    control(
        &db,
        &a,
        "cross-root",
        ModelControl::MessageAgent {
            target_id: b.clone(),
            text: "must not arrive".into(),
        },
    )
    .await;
    assert!(
        owner
            .snapshot(&b)
            .await
            .unwrap()
            .snapshot
            .mailbox
            .is_empty()
    );
    assert!(
        all(&client, Cursor(0), 2)
            .await
            .iter()
            .any(|e| e.kind == "control_denied" && e.payload["reason"] == "route_denied")
    );
    let child = client
        .submit(
            "idle-child",
            Command::Spawn {
                parent_id: a.clone(),
                name: "idle child".into(),
                prompt: "work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = db.claim(&child).await.unwrap().unwrap();
    db.finish(&work, "done", false).await.unwrap();
    control(
        &db,
        &a,
        "allowed-mail",
        ModelControl::MessageAgent {
            target_id: child.clone(),
            text: "ordinary mail".into(),
        },
    )
    .await;
    let idle = client.snapshot(&child).await.unwrap().snapshot;
    assert_eq!(
        idle.agent.state,
        AgentState::Idle,
        "ordinary model mail cannot start an echo turn"
    );
    assert_eq!(
        idle.mailbox
            .iter()
            .filter(|m| m.source_id.as_deref() == Some(a.as_str()) && m.content == "ordinary mail")
            .count(),
        1
    );
    let forged = demi_core::ProposedToolCall {
        id: "forged".into(),
        name: "request_input".into(),
        arguments_json: format!(r#"{{"actor_id":"{b}","question":"ignored actor"}}"#),
    };
    assert_eq!(
        ModelControl::from_proposal(&forged).unwrap(),
        ModelControl::RequestInput {
            question: "ignored actor".into()
        }
    );
}

struct ProgressProvider {
    emitted: Arc<Semaphore>,
    release: Arc<Semaphore>,
}
#[async_trait::async_trait]
impl Provider for ProgressProvider {
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_typed(
        &self,
        work: Work,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        for i in 0..80 {
            let _ = progress.send(ProviderProgress {
                agent_id: work.agent.id.clone(),
                run_id: work.run_id.clone(),
                invocation_id: format!("provider:{}", work.run_id),
                kind: ProviderProgressKind::TextBytes(i),
            });
        }
        self.emitted.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("durable despite lost progress".into()),
            response: None,
        })
    }
}

#[tokio::test]
async fn progress_is_bounded_scoped_lossy_and_final_state_survives_missed_telemetry() {
    let db = Store::memory().await.unwrap();
    let owner = db.local_client();
    let a = root(&owner, "a").await;
    let b = root(&owner, "b").await;
    let client = owner.for_root(&a).await.unwrap();
    let other = owner.for_root(&b).await.unwrap();
    let emitted = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let runtime = Runtime::start(
        db.clone(),
        Arc::new(ProgressProvider {
            emitted: emitted.clone(),
            release: release.clone(),
        }),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(2),
        },
    )
    .await
    .unwrap();
    let foreign = Store::memory().await.unwrap();
    assert!(foreign.local_client().subscribe_progress(&runtime).is_err());
    let mut progress = client.subscribe_progress(&runtime).unwrap();
    let mut hidden = other.subscribe_progress(&runtime).unwrap();
    client.submit("task", send(&a, "work")).await.unwrap();
    timeout(Duration::from_secs(3), emitted.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert_eq!(progress.next().await.unwrap(), ProgressUpdate::Lagged);
    assert!(
        matches!(progress.next().await.unwrap(), ProgressUpdate::Progress(p) if p.agent_id == a)
    );
    assert_eq!(hidden.next().await.unwrap(), ProgressUpdate::Lagged);
    assert!(
        timeout(Duration::from_millis(20), hidden.next())
            .await
            .is_err()
    );
    drop(progress);
    drop(hidden);
    release.add_permits(1);
    timeout(Duration::from_secs(3), async {
        loop {
            let view = client.snapshot(&a).await.unwrap();
            if view.snapshot.messages.iter().any(|m| m.role == "assistant") {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    assert!(
        client
            .snapshot(&a)
            .await
            .unwrap()
            .snapshot
            .messages
            .iter()
            .any(|m| m.content == "durable despite lost progress")
    );
    assert!(
        all(&client, Cursor(0), 2)
            .await
            .iter()
            .any(|e| e.kind == "finished")
    );
}
