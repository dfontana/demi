use demi_core::{
    AgentState, Command, EffectClass, InvocationIntent, ProposedToolCall, ProviderResponse,
    ProviderSelection, ProviderUsage, RootPolicy, RunAuthority, Store as CoreStore, TaskKind, Work,
};
use std::{collections::HashMap, ops::Deref, path::Path, sync::Mutex};

// Test host keeps opaque authorities outside Work and provider payloads.
struct Store {
    inner: CoreStore,
    authorities: Mutex<HashMap<String, RunAuthority>>,
}
impl Deref for Store {
    type Target = CoreStore;
    fn deref(&self) -> &CoreStore {
        &self.inner
    }
}
impl Store {
    async fn memory() -> anyhow::Result<Self> {
        Ok(Self {
            inner: CoreStore::memory().await?,
            authorities: Mutex::new(HashMap::new()),
        })
    }
    async fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        Ok(Self {
            inner: CoreStore::open(path).await?,
            authorities: Mutex::new(HashMap::new()),
        })
    }
    async fn claim(&self, agent: &str) -> anyhow::Result<Option<Work>> {
        let Some((work, auth)) = self.inner.claim_authorized(agent).await? else {
            return Ok(None);
        };
        self.authorities
            .lock()
            .unwrap()
            .insert(work.run_id.clone(), auth);
        Ok(Some(work))
    }
}

async fn root(db: &Store) -> String {
    db.execute(
        "root",
        Command::CreateRoot {
            name: "owner".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn child(db: &Store, parent: &str, key: &str) -> String {
    db.execute(
        key,
        Command::Spawn {
            parent_id: parent.into(),
            name: key.into(),
            prompt: "work".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn propose(db: &Store, work: &Work, call_id: &str, name: &str, args: serde_json::Value) {
    let id = format!("provider:{}", work.run_id);
    db.prepare_provider_invocation(
        InvocationIntent {
            id: id.clone(),
            run_id: work.run_id.clone(),
            agent_id: work.agent.id.clone(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "1".into(),
            target: "openai".into(),
            scope: work.agent.root_id.clone(),
            policy: "test".into(),
            operation_fingerprint: work.run_id.clone(),
            recipient_key: None,
            retry_of: None,
        },
        Some(ProviderSelection {
            provider: "openai".into(),
            model: "fixture".into(),
        }),
    )
    .await
    .unwrap();
    assert!(db.start_invocation(&id).await.unwrap());
    let response = ProviderResponse {
        text: "control".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: call_id.into(),
            name: name.into(),
            arguments_json: args.to_string(),
        }],
    };
    let authority = db.authorities.lock().unwrap().remove(&work.run_id).unwrap();
    assert!(
        db.finish_authorized_provider_invocation(&authority, &id, "control", false, Some(response))
            .await
            .unwrap()
    );
}
fn results(work: &Work, call: &str) -> Vec<serde_json::Value> {
    work.messages
        .iter()
        .filter(|m| m.role == "tool_result")
        .map(|m| serde_json::from_str::<serde_json::Value>(&m.content).unwrap())
        .filter(|value| value["call_id"] == call)
        .collect()
}

#[tokio::test]
async fn opaque_authority_rejects_wrong_store_stale_and_legacy_control_dispatch() {
    let db = CoreStore::memory().await.unwrap();
    let other = CoreStore::memory().await.unwrap();
    let root = db
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    db.execute(
        "send",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "work".into(),
        },
    )
    .await
    .unwrap();
    let (work, authority) = db.claim_authorized(&root).await.unwrap().unwrap();
    let mut forged = work.clone();
    forged.agent.id = "forged".into();
    assert!(!db.finish(&forged, "forged", false).await.unwrap());
    let id = format!("provider:{}", work.run_id);
    db.prepare_provider_invocation(
        InvocationIntent {
            id: id.clone(),
            run_id: work.run_id.clone(),
            agent_id: root.clone(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "1".into(),
            target: "openai".into(),
            scope: root.clone(),
            policy: "test".into(),
            operation_fingerprint: work.run_id.clone(),
            recipient_key: None,
            retry_of: None,
        },
        Some(ProviderSelection {
            provider: "openai".into(),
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
        tool_calls: vec![ProposedToolCall {
            id: "c1".into(),
            name: "spawn_agent".into(),
            arguments_json: serde_json::json!({"name":"worker","prompt":"work"}).to_string(),
        }],
    };
    assert!(
        db.finish_provider_invocation(&id, "control", false, Some(response.clone()))
            .await
            .is_err()
    );
    assert!(
        other
            .finish_authorized_provider_invocation(
                &authority,
                &id,
                "control",
                false,
                Some(response.clone())
            )
            .await
            .is_err()
    );
    assert_eq!(db.agents().await.unwrap().len(), 1);
    db.execute(
        "cancel",
        Command::Cancel {
            target_id: root.clone(),
        },
    )
    .await
    .unwrap();
    assert!(
        !db.finish_authorized_provider_invocation(
            &authority,
            &id,
            "control",
            false,
            Some(response)
        )
        .await
        .unwrap()
    );
    assert_eq!(db.agents().await.unwrap().len(), 1);
}

#[tokio::test]
async fn typed_coding_delegates_first_and_fanout_is_atomic() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    // Plain input is General: no keyword classifier and no implicit child.
    db.execute(
        "plain",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "code this".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(db.agents().await.unwrap().len(), 1);
    let work = db.claim(&root).await.unwrap().unwrap();
    db.finish(&work, "ack", false).await.unwrap();
    db.execute(
        "code",
        Command::SubmitTask {
            root_id: root.clone(),
            text: "implement".into(),
            kind: TaskKind::Coding,
            fanout: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    assert!(db.claim(&root).await.unwrap().is_none());
    let child = db
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.parent_id.as_deref() == Some(&root))
        .unwrap();
    assert_eq!(child.state, AgentState::Ready);
    let work = db.claim(&child.id).await.unwrap().unwrap();
    db.finish(&work, "done", false).await.unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    // A rejected batch never leaves half-created children.
    let parent = db.claim(&root).await.unwrap().unwrap();
    db.finish(&parent, "root done", false).await.unwrap();
    let before = db.agents().await.unwrap().len();
    assert!(
        db.execute(
            "too-many",
            Command::SubmitTask {
                root_id: root.clone(),
                text: "work".into(),
                kind: TaskKind::Coding,
                fanout: 9
            }
        )
        .await
        .is_err()
    );
    assert_eq!(db.agents().await.unwrap().len(), before);
    db.set_root_policy(
        &root,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 2,
            max_child_turns: 4,
            max_parent_turns: 2,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    assert!(
        db.execute(
            "over-policy",
            Command::SubmitTask {
                root_id: root.clone(),
                text: "work".into(),
                kind: TaskKind::Coding,
                fanout: 3
            }
        )
        .await
        .is_err()
    );
    assert_eq!(db.agents().await.unwrap().len(), before);
    assert!(
        db.events(0, 100)
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "command_denied" && e.payload["reason"] == "fanout_limit")
    );
    db.set_root_policy(
        &root,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 4,
            max_parent_turns: 2,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    db.execute(
        "fanout",
        Command::SubmitTask {
            root_id: root.clone(),
            text: "work".into(),
            kind: TaskKind::Coding,
            fanout: 2,
        },
    )
    .await
    .unwrap();
    assert_eq!(db.agents().await.unwrap().len(), before + 2);
    let unrelated = self::child(&db, &root, "unrelated").await;
    let batch: Vec<_> = db
        .agents()
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.name.starts_with("coding-") && a.state == AgentState::Ready)
        .collect();
    assert_eq!(batch.len(), 2);
    let first = db.claim(&batch[0].id).await.unwrap().unwrap();
    db.finish(&first, "one", false).await.unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    let second = db.claim(&batch[1].id).await.unwrap().unwrap();
    db.finish(&second, "two", false).await.unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(
        db.snapshot(&unrelated).await.unwrap().agent.state,
        AgentState::Ready
    );
}

#[tokio::test]
async fn authorized_routes_recursive_grant_wait_before_and_after_completion() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    let a = child(&db, &root, "a").await;
    let b = child(&db, &root, "b").await;
    let w = db.claim(&a).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "deny-recursive",
        "spawn_agent",
        serde_json::json!({"name":"grand","prompt":"hi"}),
    )
    .await;
    let w = db.claim(&a).await.unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(
            results(&w, "deny-recursive")[0]["text"].as_str().unwrap()
        )
        .unwrap()["error"],
        "spawn_denied"
    );
    propose(
        &db,
        &w,
        "deny-sibling",
        "message_agent",
        serde_json::json!({"target_id":b,"text":"ping"}),
    )
    .await;
    assert!(
        db.snapshot(&b)
            .await
            .unwrap()
            .mailbox
            .iter()
            .all(|m| m.content != "ping")
    );
    let other = db
        .execute(
            "other-root",
            Command::CreateRoot {
                name: "other".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let w = db.claim(&a).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "deny-cross-root",
        "message_agent",
        serde_json::json!({"target_id":other,"text":"secret"}),
    )
    .await;
    assert!(db.snapshot(&other).await.unwrap().mailbox.is_empty());
    db.set_agent_grant(&a, true, true).await.unwrap();
    let w = db.claim(&a).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "allowed-sibling",
        "message_agent",
        serde_json::json!({"target_id":b,"text":"ping"}),
    )
    .await;
    assert!(
        db.snapshot(&b)
            .await
            .unwrap()
            .mailbox
            .iter()
            .any(|m| m.content == "ping")
    );
    let w = db.claim(&a).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "spawn",
        "spawn_agent",
        serde_json::json!({"name":"grand","prompt":"task"}),
    )
    .await;
    let w = db.claim(&a).await.unwrap().unwrap();
    let receipt: serde_json::Value =
        serde_json::from_str(results(&w, "spawn")[0]["text"].as_str().unwrap()).unwrap();
    let grand = receipt["child_id"].as_str().unwrap().to_owned();
    propose(
        &db,
        &w,
        "await",
        "await_agent",
        serde_json::json!({"child_id":grand}),
    )
    .await;
    assert_eq!(
        db.snapshot(&a).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    assert!(db.claim(&a).await.unwrap().is_none());
    let child_work = db.claim(&grand).await.unwrap().unwrap();
    db.finish(&child_work, "child result", false).await.unwrap();
    assert!(!db.finish(&child_work, "duplicate", false).await.unwrap());
    let w = db.claim(&a).await.unwrap().unwrap();
    assert_eq!(results(&w, "await").len(), 1);
    assert!(
        results(&w, "await")[0]["text"]
            .as_str()
            .unwrap()
            .contains("child result")
    );
    let awaited: serde_json::Value =
        serde_json::from_str(results(&w, "await")[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(awaited["run_id"], child_work.run_id);
    assert_eq!(awaited["generation"], child_work.generation);
    assert_eq!(awaited["task_epoch"], 1);
    // Already terminal child returns a result without a registered wait.
    propose(
        &db,
        &w,
        "await-after",
        "await_agent",
        serde_json::json!({"child_id":grand}),
    )
    .await;
    let w = db.claim(&a).await.unwrap().unwrap();
    assert_eq!(results(&w, "await-after").len(), 1);
    assert_eq!(
        db.snapshot(&a).await.unwrap().agent.state,
        AgentState::Running
    );
    let count = db.agents().await.unwrap().len();
    propose(
        &db,
        &w,
        "second-spawn",
        "spawn_agent",
        serde_json::json!({"name":"extra","prompt":"work"}),
    )
    .await;
    assert_eq!(db.agents().await.unwrap().len(), count);
    let w = db.claim(&a).await.unwrap().unwrap();
    assert!(
        results(&w, "second-spawn")[0]["text"]
            .as_str()
            .unwrap()
            .contains("spawn_denied")
    );
}

#[tokio::test]
async fn durable_input_wait_and_owner_reply_are_tool_results() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wait.db");
    let db = Store::open(&path).await.unwrap();
    let root = root(&db).await;
    db.execute(
        "start",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "start".into(),
        },
    )
    .await
    .unwrap();
    let w = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "input",
        "request_input",
        serde_json::json!({"question":"Which choice?"}),
    )
    .await;
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingInput
    );
    drop(db);
    let db = loop {
        if let Ok(db) = Store::open(&path).await {
            break db;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };
    assert_eq!(db.recover().await.unwrap(), 0);
    assert!(db.claim(&root).await.unwrap().is_none());
    db.execute(
        "steer-wait",
        Command::Steer {
            target_id: root.clone(),
            text: "queued steering".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingInput
    );
    assert!(
        !db.snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.content == "queued steering")
    );
    db.execute(
        "reply",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "yes".into(),
        },
    )
    .await
    .unwrap();
    let w = db.claim(&root).await.unwrap().unwrap();
    assert_eq!(results(&w, "input").len(), 1);
    assert!(
        w.messages
            .iter()
            .position(|m| m.role == "tool_result")
            .unwrap()
            < w.messages
                .iter()
                .position(|m| m.content == "queued steering")
                .unwrap()
    );
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Running
    );
}

#[tokio::test]
async fn repeated_message_and_await_ids_never_duplicate_mail_or_wake() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    let c = child(&db, &root, "c").await;
    let work = db.claim(&c).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "msg-1",
        "message_agent",
        serde_json::json!({"target_id":root,"text":"single"}),
    )
    .await;
    assert_eq!(
        db.snapshot(&root)
            .await
            .unwrap()
            .mailbox
            .iter()
            .find(|m| m.content == "single")
            .unwrap()
            .kind,
        "agent_message"
    );
    db.execute(
        "owner-source",
        Command::Send {
            target_id: root.clone(),
            source_id: Some(c.clone()),
            text: "owner text".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.snapshot(&root)
            .await
            .unwrap()
            .mailbox
            .iter()
            .find(|m| m.content == "owner text")
            .unwrap()
            .kind,
        "send"
    );
    assert_eq!(
        db.snapshot(&root)
            .await
            .unwrap()
            .mailbox
            .iter()
            .filter(|m| m.content == "single")
            .count(),
        1
    );
    // Neither model mail nor a legacy sender-ID field grants owner wake/answer.
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert!(db.claim(&root).await.unwrap().is_none());
    let work = db.claim(&c).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "msg-1",
        "message_agent",
        serde_json::json!({"target_id":root,"text":"single"}),
    )
    .await;
    assert_eq!(
        db.snapshot(&c).await.unwrap().agent.state,
        AgentState::Ready
    );
    let work = db.claim(&c).await.unwrap().unwrap();
    assert_eq!(results(&work, "msg-1").len(), 2);
    db.finish(&work, "done", false).await.unwrap();
    assert_eq!(
        db.snapshot(&root)
            .await
            .unwrap()
            .mailbox
            .iter()
            .filter(|m| m.content == "single")
            .count(),
        1
    );

    let db = Store::memory().await.unwrap();
    let root = self::root(&db).await;
    let c = child(&db, &root, "c").await;
    db.execute(
        "send",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "await".into(),
        },
    )
    .await
    .unwrap();
    let work = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "wait-1",
        "await_agent",
        serde_json::json!({"child_id":c}),
    )
    .await;
    let child_work = db.claim(&c).await.unwrap().unwrap();
    db.finish(&child_work, "done", false).await.unwrap();
    let work = db.claim(&root).await.unwrap().unwrap();
    assert_eq!(results(&work, "wait-1").len(), 1);
    propose(
        &db,
        &work,
        "wait-1",
        "await_agent",
        serde_json::json!({"child_id":c}),
    )
    .await;
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(
        db.snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.role == "tool_result")
            .count(),
        2
    );
}

#[tokio::test]
async fn call_id_reuse_and_round_limit_park_without_duplicate_operation() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    db.set_root_policy(
        &root,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 4,
            max_parent_turns: 2,
            max_tool_rounds: 2,
        },
    )
    .await
    .unwrap();
    db.execute(
        "send",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "start".into(),
        },
    )
    .await
    .unwrap();
    let w = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "one",
        "spawn_agent",
        serde_json::json!({"name":"worker","prompt":"work"}),
    )
    .await;
    assert_eq!(db.agents().await.unwrap().len(), 2);
    let w = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "one",
        "spawn_agent",
        serde_json::json!({"name":"worker","prompt":"work"}),
    )
    .await;
    assert_eq!(db.agents().await.unwrap().len(), 2);
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    let w = db.claim(&root).await.unwrap().unwrap();
    assert_eq!(results(&w, "one").len(), 2);
    db.finish(&w, "done", false).await.unwrap();
    assert!(
        !db.events(0, 100)
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "control_denied" && e.payload["reason"] == "call_id_reused")
    );

    let db = Store::memory().await.unwrap();
    let root = self::root(&db).await;
    db.set_root_policy(
        &root,
        RootPolicy {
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
    db.execute(
        "send",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "start".into(),
        },
    )
    .await
    .unwrap();
    let w = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "one",
        "message_agent",
        serde_json::json!({"target_id":"wrong","text":"no"}),
    )
    .await;
    let w = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "two",
        "spawn_agent",
        serde_json::json!({"name":"worker","prompt":"work"}),
    )
    .await;
    assert_eq!(db.agents().await.unwrap().len(), 1);
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    let msg = db
        .snapshot(&root)
        .await
        .unwrap()
        .messages
        .into_iter()
        .find(|m| m.role == "tool_result" && m.content.contains("two"))
        .unwrap();
    assert!(msg.content.contains("tool_round_limit"));
}

#[tokio::test]
async fn child_provider_error_unblocks_await_with_terminal_error() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    let child = child(&db, &root, "child").await;
    db.execute(
        "send",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "wait".into(),
        },
    )
    .await
    .unwrap();
    let work = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "await-error",
        "await_agent",
        serde_json::json!({"child_id":child}),
    )
    .await;
    let work = db.claim(&child).await.unwrap().unwrap();
    let invocation = format!("provider:{}", work.run_id);
    db.prepare_invocation(InvocationIntent {
        id: invocation.clone(),
        run_id: work.run_id.clone(),
        agent_id: child.clone(),
        generation: work.generation,
        class: EffectClass::ProviderBillable,
        version: "1".into(),
        target: "fixture".into(),
        scope: root.clone(),
        policy: "test".into(),
        operation_fingerprint: work.run_id.clone(),
        recipient_key: None,
        retry_of: None,
    })
    .await
    .unwrap();
    db.start_invocation(&invocation).await.unwrap();
    db.fail_invocation(&invocation, "test failure")
        .await
        .unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    let work = db.claim(&root).await.unwrap().unwrap();
    let result: serde_json::Value =
        serde_json::from_str(results(&work, "await-error")[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["status"], "error");
}

#[tokio::test]
async fn parked_await_restart_cancel_wakes_once_and_queues_owner_steer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("park.db");
    let db = Store::open(&path).await.unwrap();
    let root = root(&db).await;
    let c = child(&db, &root, "c").await;
    db.execute(
        "parent-task",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "delegate".into(),
        },
    )
    .await
    .unwrap();
    let work = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "wait",
        "await_agent",
        serde_json::json!({"child_id":c,"actor_id":root}),
    )
    .await;
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    db.execute(
        "steer",
        Command::Steer {
            target_id: root.clone(),
            text: "first".into(),
        },
    )
    .await
    .unwrap();
    db.execute(
        "send",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "second".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    assert!(
        !db.snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.content == "first" || m.content == "second")
    );
    drop(db);
    let db = loop {
        if let Ok(db) = Store::open(&path).await {
            break db;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };
    assert_eq!(db.recover().await.unwrap(), 0);
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    db.execute(
        "cancel-child",
        Command::Cancel {
            target_id: c.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    let work = db.claim(&root).await.unwrap().unwrap();
    let outcome: serde_json::Value =
        serde_json::from_str(results(&work, "wait")[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(outcome["status"], "cancelled");
    assert_eq!(results(&work, "wait").len(), 1);
    let queued: Vec<_> = work.mail.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(queued, ["first", "second"]);
    let projected: Vec<_> = work
        .messages
        .iter()
        .filter(|m| m.role == "user" && (m.content == "first" || m.content == "second"))
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(projected, ["first", "second"]);
    assert!(
        work.messages
            .iter()
            .position(|m| m.role == "tool_result")
            .unwrap()
            < work
                .messages
                .iter()
                .position(|m| m.content == "first")
                .unwrap()
    );
    db.finish(&work, "done", false).await.unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Idle
    );
}

#[tokio::test]
async fn policy_limits_are_atomic_and_claim_preserves_root_slot() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    db.set_root_policy(
        &root,
        RootPolicy {
            max_agents: 3,
            max_depth: 2,
            max_pending_mail: 8,
            max_children: 2,
            max_child_turns: 1,
            max_parent_turns: 1,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let a = child(&db, &root, "a").await;
    let b = child(&db, &root, "b").await;
    assert!(
        db.execute(
            "c",
            Command::Spawn {
                parent_id: root.clone(),
                name: "c".into(),
                prompt: "work".into()
            }
        )
        .await
        .is_err()
    );
    let a_work = db.claim(&a).await.unwrap().unwrap();
    assert!(db.claim(&b).await.unwrap().is_none());
    db.execute(
        "root-mail",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "owner".into(),
        },
    )
    .await
    .unwrap();
    assert!(db.claim(&root).await.unwrap().is_some());
    db.finish(&a_work, "done", false).await.unwrap();
    assert!(db.claim(&b).await.unwrap().is_some());
}

#[tokio::test]
async fn tool_round_quota_resets_only_on_new_owner_task() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    db.set_root_policy(
        &root,
        RootPolicy {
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
    db.execute(
        "task-one",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "one".into(),
        },
    )
    .await
    .unwrap();
    let w = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "task-one-call",
        "message_agent",
        serde_json::json!({"target_id":"invalid","text":"no"}),
    )
    .await;
    let w = db.claim(&root).await.unwrap().unwrap();
    db.finish(&w, "finished", false).await.unwrap();
    db.execute(
        "task-two",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "two".into(),
        },
    )
    .await
    .unwrap();
    let w = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &w,
        "task-two-call",
        "message_agent",
        serde_json::json!({"target_id":"invalid","text":"no"}),
    )
    .await;
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
}

#[tokio::test]
async fn resolved_control_does_not_block_explicit_retry_of_later_provider_failure() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    db.execute(
        "send",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "work".into(),
        },
    )
    .await
    .unwrap();
    let work = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "result-1",
        "message_agent",
        serde_json::json!({"target_id":"invalid","text":"no"}),
    )
    .await;
    let work = db.claim(&root).await.unwrap().unwrap();
    let id = format!("provider:{}", work.run_id);
    db.prepare_invocation(InvocationIntent {
        id: id.clone(),
        run_id: work.run_id.clone(),
        agent_id: root.clone(),
        generation: work.generation,
        class: EffectClass::ProviderBillable,
        version: "1".into(),
        target: "test".into(),
        scope: root.clone(),
        policy: "test".into(),
        operation_fingerprint: work.run_id.clone(),
        recipient_key: None,
        retry_of: None,
    })
    .await
    .unwrap();
    db.start_invocation(&id).await.unwrap();
    db.fail_invocation(&id, "fixture failure").await.unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    db.execute(
        "retry",
        Command::Retry {
            target_id: root.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
}

#[tokio::test]
async fn concurrent_mail_and_claim_admission_is_atomic() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    db.set_root_policy(
        &root,
        RootPolicy {
            max_agents: 3,
            max_depth: 2,
            max_pending_mail: 3,
            max_children: 2,
            max_child_turns: 1,
            max_parent_turns: 1,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let a = child(&db, &root, "a").await;
    let b = child(&db, &root, "b").await;
    let (one, two) = tokio::join!(db.claim(&a), db.claim(&b));
    let one = one.unwrap();
    let two = two.unwrap();
    assert!(one.is_some() ^ two.is_some());
    let denied = db
        .events(0, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "claim_deferred")
        .count();
    assert_eq!(denied, 1);
    let active = one.or(two).unwrap();
    db.finish(&active, "finished", false).await.unwrap();
    let blocked = if active.agent.id == a { b } else { a };
    assert!(db.claim(&blocked).await.unwrap().is_some());

    let db = Store::memory().await.unwrap();
    let root = self::root(&db).await;
    db.set_root_policy(
        &root,
        RootPolicy {
            max_agents: 2,
            max_depth: 2,
            max_pending_mail: 1,
            max_children: 1,
            max_child_turns: 1,
            max_parent_turns: 1,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let (one, two) = tokio::join!(
        db.execute(
            "one",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "one".into()
            }
        ),
        db.execute(
            "two",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "two".into()
            }
        )
    );
    assert!(one.is_ok() ^ two.is_ok());
    assert_eq!(db.snapshot(&root).await.unwrap().mailbox.len(), 1);
    assert!(
        db.events(0, 100)
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "command_denied" && e.payload["reason"] == "mail_limit")
    );
}

#[tokio::test]
async fn child_control_round_limit_unblocks_awaited_parent_once() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    let child = self::child(&db, &root, "child").await;
    db.set_root_policy(
        &root,
        RootPolicy {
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
    db.execute(
        "task",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "wait".into(),
        },
    )
    .await
    .unwrap();
    let work = db.claim(&root).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "wait",
        "await_agent",
        serde_json::json!({"child_id":child}),
    )
    .await;
    let work = db.claim(&child).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "first",
        "message_agent",
        serde_json::json!({"target_id":root,"text":"progress"}),
    )
    .await;
    let work = db.claim(&child).await.unwrap().unwrap();
    propose(
        &db,
        &work,
        "second",
        "message_agent",
        serde_json::json!({"target_id":root,"text":"ignored"}),
    )
    .await;
    assert_eq!(
        db.snapshot(&child).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    let work = db.claim(&root).await.unwrap().unwrap();
    let values = results(&work, "wait");
    assert_eq!(values.len(), 1);
    let value: serde_json::Value =
        serde_json::from_str(values[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(value["status"], "error");
}
