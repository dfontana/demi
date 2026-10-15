//! Exact task outcomes, not "whatever the child said most recently".
use demi_core::{
    AgentState, Command, EffectClass, InvocationIntent, ProposedToolCall, ProviderResponse,
    ProviderSelection, ProviderUsage, Store, Work,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

async fn owner(db: &Store, command: Command) -> String {
    db.execute(&uuid::Uuid::new_v4().to_string(), command)
        .await
        .unwrap()
        .agent_id
}
async fn pair(db: &Store) -> (String, String) {
    let root = owner(
        db,
        Command::CreateRoot {
            name: "owner".into(),
        },
    )
    .await;
    let child = owner(
        db,
        Command::Spawn {
            parent_id: root.clone(),
            name: "child".into(),
            prompt: "task A".into(),
        },
    )
    .await;
    send(db, &root, "supervise").await;
    (root, child)
}
async fn send(db: &Store, id: &str, text: &str) {
    owner(
        db,
        Command::Send {
            target_id: id.into(),
            source_id: None,
            text: text.into(),
        },
    )
    .await;
}
async fn control(db: &Store, agent: &str, id: &str, name: &str, args: Value) {
    let (work, authority) = db
        .claim_authorized(agent)
        .await
        .unwrap()
        .expect("ready actor");
    let invocation = format!("provider:{}", work.run_id);
    db.prepare_provider_invocation(
        InvocationIntent {
            id: invocation.clone(),
            run_id: work.run_id.clone(),
            agent_id: agent.into(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "1".into(),
            target: "fixture".into(),
            scope: work.agent.root_id.clone(),
            policy: "explicit-retry".into(),
            operation_fingerprint: work.run_id.clone(),
            recipient_key: None,
            retry_of: None,
        },
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "local".into(),
        }),
    )
    .await
    .unwrap();
    assert!(db.start_invocation(&invocation).await.unwrap());
    let response = ProviderResponse {
        text: "control".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: id.into(),
            name: name.into(),
            arguments_json: args.to_string(),
        }],
    };
    assert!(
        db.finish_authorized_provider_invocation(
            &authority,
            &invocation,
            "control",
            false,
            Some(response)
        )
        .await
        .unwrap()
    );
}
async fn wait(db: &Store, root: &str, child: &str, call: &str, epoch: i64, attempt: i64) {
    control(
        db,
        root,
        call,
        "await_agent",
        json!({"child_id":child,"task_epoch":epoch,"task_attempt":attempt}),
    )
    .await;
}
async fn result(db: &Store, agent: &str, call: &str) -> Value {
    let records: Vec<Value> = db
        .snapshot(agent)
        .await
        .unwrap()
        .messages
        .into_iter()
        .filter(|m| m.role == "tool_result")
        .map(|m| serde_json::from_str(&m.content).unwrap())
        .filter(|v: &Value| v["call_id"] == call)
        .collect();
    assert_eq!(records.len(), 1, "result must deliver exactly once");
    serde_json::from_str(records[0]["text"].as_str().unwrap()).unwrap()
}
async fn finish(db: &Store, agent: &str, text: &str) -> Work {
    let work = db.claim(agent).await.unwrap().expect("ready worker");
    assert!(db.finish(&work, text, false).await.unwrap());
    work
}
async fn reopen(path: &Path) -> Store {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(path).await {
                Ok(db) => break db,
                Err(e) if e.to_string().contains("already open") => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(e) => panic!("unexpected reopen failure: {e:#}"),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn delayed_await_selects_exact_old_task_and_idle_steer_begins_new_task() {
    let db = Store::memory().await.unwrap();
    let (root, child) = pair(&db).await;
    let first = finish(&db, &child, "answer A").await;
    send(&db, &child, "task B").await;
    let second = finish(&db, &child, "answer B").await;
    wait(&db, &root, &child, "await-A", 1, 1).await;
    let a = result(&db, &root, "await-A").await;
    assert_eq!(a["text"], "answer A");
    assert_eq!(a["run_id"], first.run_id);
    assert_eq!(a["task_epoch"], 1);
    wait(&db, &root, &child, "await-B", 2, 1).await;
    assert_eq!(result(&db, &root, "await-B").await["run_id"], second.run_id);

    owner(
        &db,
        Command::Steer {
            target_id: child.clone(),
            text: "task C".into(),
        },
    )
    .await;
    let third = finish(&db, &child, "answer C").await;
    wait(&db, &root, &child, "await-C", 3, 1).await;
    let c = result(&db, &root, "await-C").await;
    assert_eq!(c["text"], "answer C");
    assert_eq!(c["run_id"], third.run_id);
    // A later cancel cannot rewrite completed C (nor completed A).
    owner(
        &db,
        Command::Cancel {
            target_id: child.clone(),
        },
    )
    .await;
    wait(&db, &root, &child, "await-C-again", 3, 1).await;
    assert_eq!(result(&db, &root, "await-C-again").await, c);
    assert!(!db.finish(&first, "late A", false).await.unwrap());
}

#[tokio::test]
async fn explicit_retry_is_another_attempt_and_cannot_rewake_the_old_wait() {
    let db = Store::memory().await.unwrap();
    let (root, child) = pair(&db).await;
    wait(&db, &root, &child, "first-wait", 1, 1).await;
    let failed = db.claim(&child).await.unwrap().unwrap();
    assert!(
        db.interrupt(&failed, "uncertain provider outcome")
            .await
            .unwrap()
    );
    let old = result(&db, &root, "first-wait").await;
    assert_eq!(old["status"], "error");
    assert_eq!(old["run_id"], failed.run_id);
    owner(
        &db,
        Command::Retry {
            target_id: child.clone(),
        },
    )
    .await;
    let retried = finish(&db, &child, "retry result").await;
    assert!(
        !db.finish(&failed, "late first attempt", false)
            .await
            .unwrap()
    );
    assert_eq!(result(&db, &root, "first-wait").await, old);
    assert_eq!(
        db.events(0, 1000)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.kind == "child_wait_delivered")
            .count(),
        1
    );
    wait(&db, &root, &child, "old-attempt", 1, 1).await;
    assert_eq!(result(&db, &root, "old-attempt").await, old);
    wait(&db, &root, &child, "new-attempt", 1, 2).await;
    let new = result(&db, &root, "new-attempt").await;
    assert_eq!(new["text"], "retry result");
    assert_eq!(new["run_id"], retried.run_id);
    assert_eq!(new["task_epoch"], 1); // epoch/tool budget did not reset on Retry
    assert_eq!(new["task_attempt"], 2);
}

#[tokio::test]
async fn queued_input_is_current_task_continuation_ordered_after_response_across_restart() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("wait.sqlite");
    let db = Store::open(&path).await.unwrap();
    let (root, child) = pair(&db).await;
    wait(&db, &root, &child, "wait", 1, 1).await;
    let running = db.claim(&child).await.unwrap().unwrap();
    owner(
        &db,
        Command::Steer {
            target_id: child.clone(),
            text: "steer current task".into(),
        },
    )
    .await;
    send(&db, &child, "queued follow-up").await;
    assert!(
        db.finish(&running, "intermediate reply", false)
            .await
            .unwrap()
    );
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    assert_eq!(
        db.snapshot(&child).await.unwrap().agent.state,
        AgentState::Ready
    );
    drop(db);
    let db = reopen(&path).await;
    assert_eq!(db.recover().await.unwrap(), 0); // no billable call/wait replay
    let continuation = db.claim(&child).await.unwrap().unwrap();
    let tail: Vec<&str> = continuation
        .messages
        .iter()
        .rev()
        .take(3)
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        tail,
        [
            "queued follow-up",
            "steer current task",
            "intermediate reply"
        ]
    );
    let request = demi_core::project(
        &continuation,
        ProviderSelection {
            provider: "fixture".into(),
            model: "local".into(),
        },
    )
    .unwrap();
    assert!(
        request
            .context
            .last()
            .unwrap()
            .text
            .contains("queued follow-up")
    );
    assert!(
        db.finish(&continuation, "terminal answer", false)
            .await
            .unwrap()
    );
    let delivered = result(&db, &root, "wait").await;
    assert_eq!(delivered["run_id"], continuation.run_id);
    assert_eq!(delivered["task_epoch"], 1);
    assert_eq!(delivered["task_attempt"], 1);
    assert_eq!(delivered["text"], "terminal answer");
    assert!(
        !db.finish(&running, "stale intermediate", false)
            .await
            .unwrap()
    );
    drop(db);
    let db = reopen(&path).await;
    assert_eq!(db.recover().await.unwrap(), 0);
    assert_eq!(result(&db, &root, "wait").await, delivered);
    assert_eq!(
        db.events(0, 1000)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.kind == "child_wait_delivered")
            .count(),
        1
    );
}

#[tokio::test]
async fn replaying_a_saved_receipt_cannot_evade_the_provider_round_budget() {
    let db = Store::memory().await.unwrap();
    let (root, child) = pair(&db).await;
    db.set_root_policy(
        &root,
        demi_core::RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 4,
            max_parent_turns: 2,
            max_tool_rounds: 1,
        },
    )
    .await
    .unwrap();
    for _ in 0..2 {
        control(
            &db,
            &root,
            "same-receipt",
            "message_agent",
            json!({"target_id":child,"text":"one delivery"}),
        )
        .await;
    }
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert_eq!(
        db.snapshot(&child)
            .await
            .unwrap()
            .mailbox
            .iter()
            .filter(|m| m.content == "one delivery")
            .count(),
        1
    );
    assert!(
        db.events(0, 1000)
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "control_denied" && e.payload["reason"] == "tool_round_limit")
    );
}

#[tokio::test]
async fn spawn_receipt_names_the_original_task_for_a_delayed_await() {
    let db = Store::memory().await.unwrap();
    let root = owner(
        &db,
        Command::CreateRoot {
            name: "root".into(),
        },
    )
    .await;
    send(&db, &root, "delegate").await;
    control(
        &db,
        &root,
        "spawn",
        "spawn_agent",
        json!({"name":"worker","prompt":"A"}),
    )
    .await;
    let receipt = result(&db, &root, "spawn").await;
    let child = receipt["child_id"].as_str().unwrap();
    let original = finish(&db, child, "original result").await;
    send(&db, child, "new owner task").await;
    finish(&db, child, "newer unrelated result").await;
    wait(
        &db,
        &root,
        child,
        "original",
        receipt["task_epoch"].as_i64().unwrap(),
        receipt["task_attempt"].as_i64().unwrap(),
    )
    .await;
    let response = result(&db, &root, "original").await;
    assert_eq!(response["run_id"], original.run_id);
    assert_eq!(response["text"], "original result");
}

#[tokio::test]
async fn genuine_v3_upgrade_does_not_invent_legacy_task_result_provenance() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("legacy.sqlite");
    let db = Store::open(&path).await.unwrap();
    let (root, child) = pair(&db).await;
    finish(&db, &child, "legacy answer").await;
    drop(db);
    // Drain the Store close barrier before constructing an actual pre-v4 layout.
    drop(reopen(&path).await);
    let sql = tokio_rusqlite::Connection::open(&path).await.unwrap();
    sql.call(|db| {
        db.execute_batch(
            "DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; DROP TABLE workspace_grants; DROP TABLE waits; DROP TABLE task_results;
        DROP TABLE control_calls; DROP TABLE agent_grants; DROP TABLE root_policy;
        ALTER TABLE agents DROP COLUMN task_epoch; ALTER TABLE agents DROP COLUMN task_attempt;
        ALTER TABLE runs DROP COLUMN task_epoch; ALTER TABLE runs DROP COLUMN task_attempt;
        ALTER TABLE mail DROP COLUMN deferred_message; PRAGMA user_version=3;",
        )
    })
    .await
    .unwrap();
    sql.close().await.unwrap();
    let db = reopen(&path).await;
    control(
        &db,
        &root,
        "legacy-wait",
        "await_agent",
        json!({"child_id":child}),
    )
    .await;
    let outcome = result(&db, &root, "legacy-wait").await;
    assert_eq!(outcome["status"], "unavailable_legacy_outcome");
    assert_eq!(outcome["text"], "");
    assert!(
        !db.search(&root, "legacy answer", 10)
            .await
            .unwrap()
            .is_empty()
    );
    send(&db, &child, "first post-upgrade task").await;
    let post = finish(&db, &child, "new answer").await;
    wait(&db, &root, &child, "new-wait", 1, 1).await;
    assert_eq!(result(&db, &root, "new-wait").await["run_id"], post.run_id);
}
