use demi_core::{AgentState, Command, RootPolicy, Store};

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

#[tokio::test]
async fn unrequested_agent_message_never_wakes_idle_parent_or_echoes() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    let child = db
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.clone(),
                name: "child".into(),
                prompt: "task".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = db.claim(&child).await.unwrap().unwrap();
    db.finish(&work, "done", false).await.unwrap();
    db.execute(
        "agent-mail",
        Command::Send {
            target_id: root.clone(),
            source_id: Some(child),
            text: "ping".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert!(db.claim(&root).await.unwrap().is_none());
    db.execute(
        "owner-mail",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "continue".into(),
        },
    )
    .await
    .unwrap();
    let work = db.claim(&root).await.unwrap().unwrap();
    assert!(work.messages.iter().any(|m| m.content == "ping"));
}

#[tokio::test]
async fn child_notice_does_not_bypass_pending_mail_limit() {
    let db = Store::memory().await.unwrap();
    let root = root(&db).await;
    db.set_root_policy(
        &root,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 1,
            max_children: 8,
            max_child_turns: 4,
            max_parent_turns: 2,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let child = db
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.clone(),
                name: "child".into(),
                prompt: "task".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = db.claim(&child).await.unwrap().unwrap();
    db.execute(
        "owner-mail",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "queued".into(),
        },
    )
    .await
    .unwrap();
    assert!(db.finish(&work, "done", false).await.unwrap());
    assert_eq!(db.snapshot(&root).await.unwrap().mailbox.len(), 1);
    assert_eq!(
        db.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(
        db.events(0, 100)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.kind == "child_completed" && e.payload["notice_queued"] == false)
            .count(),
        1
    );
}
