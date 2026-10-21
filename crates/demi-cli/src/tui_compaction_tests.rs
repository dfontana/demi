use super::*;
use demi_core::{
    ProviderFailure, ProviderProgress, ProviderRequest, ProviderResponse, ProviderSelection,
    ProviderUsage, TurnOutcome, Work,
};
struct Summarizer;
#[async_trait::async_trait]
impl Provider for Summarizer {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "small".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        panic!("maintenance must not run normal turn")
    }
    async fn summarize(
        &self,
        _: Work,
        r: ProviderRequest,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<ProviderResponse, ProviderFailure> {
        assert!(r.context.last().unwrap().text.contains("remaining tests"));
        Ok(ProviderResponse{text:"Nonverbatim fixture: goals and remaining test work retained; inspect original evidence.".into(),response_id:None,usage:ProviderUsage{input_tokens:Some(80),output_tokens:Some(10),total_tokens:Some(90)},tool_calls:vec![]})
    }
}
struct UnavailableSummary;
#[async_trait::async_trait]
impl Provider for UnavailableSummary {
    fn selection(&self) -> Option<ProviderSelection> {
        Summarizer.selection()
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        Ok(TurnOutcome::Reply("fresh ordinary answer".into()))
    }
    async fn summarize(
        &self,
        _: Work,
        _: ProviderRequest,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<ProviderResponse, ProviderFailure> {
        Err(ProviderFailure::new(
            demi_core::ProviderErrorKind::Transport,
        ))
    }
}
async fn history(store: &Store, root: &str) {
    for n in 0..6 {
        store
            .execute(
                &format!("send{n}"),
                demi_core::Command::Send {
                    target_id: root.into(),
                    source_id: None,
                    text: format!("goal {n}"),
                },
            )
            .await
            .unwrap();
        let work = store.claim(root).await.unwrap().unwrap();
        store.finish(&work, "fixture answer", false).await.unwrap();
    }
}
#[tokio::test]
async fn picker_compact_inserts_then_explicit_submission_runs_maintenance_and_shows_usage() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            demi_core::Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    history(&store, &root).await;
    let original = store.snapshot(&root).await.unwrap().messages;
    let temp = tempfile::tempdir().unwrap();
    let host = Arc::new(demi_workspace::native_tools::OrdinaryNativeHost::new());
    let policy = store
        .native_policy(
            &root,
            host.tools(),
            demi_workspace::native_tools::OrdinaryNativeHost::execution(temp.path())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        Arc::new(Summarizer),
        RuntimeConfig::default(),
        policy.clone(),
        host,
    )
    .await
    .unwrap();
    let client = store.local_client();
    let mut app = App::with_native_policy(root.clone(), policy);
    app.attach_session(store.clone(), None);
    app.refresh(&client).await.unwrap();
    app.input = "/comp".into();
    app.input_edited();
    handle_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert_eq!(app.input, "/compact ");
    assert!(
        store
            .selected_context_summary(&root)
            .await
            .unwrap()
            .is_none()
    );
    app.input.push_str("remaining tests");
    submit_input(&mut app, &client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store
                .selected_context_summary(&root)
                .await
                .unwrap()
                .is_some()
                && store.snapshot(&root).await.unwrap().agent.state == AgentState::Idle
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    app.refresh(&client).await.unwrap();
    assert!(app.context_status.as_ref().unwrap().contains("90"));
    assert!(app.context_status.as_ref().unwrap().contains("nonverbatim"));
    assert_eq!(
        serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
        serde_json::to_value(original).unwrap()
    );
    runtime.shutdown().await.unwrap();
}

async fn bounded_compact_rejection(mode: &str) {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            demi_core::Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    if mode != "empty" {
        history(&store, &root).await;
    }
    let client = store.local_client();
    let mut target = root.clone();
    if mode == "fork" {
        let token = client.conversation(&root).await.unwrap().token;
        let boundary = store.snapshot(&root).await.unwrap().messages[10].id;
        target = client
            .fork_conversation("fork", &token.branch_id, boundary)
            .await
            .unwrap()
            .agent_id;
        let branch = client.snapshot(&target).await.unwrap().branch_id.unwrap();
        client
            .activate_conversation("activate", token, &branch, ActivationMode::Wait)
            .await
            .unwrap();
        assert_eq!(store.progress_conversation_activation().await.unwrap(), 1);
    }
    if mode == "ready" {
        store
            .execute(
                "queued",
                demi_core::Command::Send {
                    target_id: target.clone(),
                    source_id: None,
                    text: "ACCEPTED_QUEUED_INPUT".into(),
                },
            )
            .await
            .unwrap();
    }
    let before = serde_json::to_value(store.snapshot(&target).await.unwrap()).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let host = Arc::new(demi_workspace::native_tools::OrdinaryNativeHost::new());
    let policy = store
        .native_policy(
            &root,
            host.tools(),
            demi_workspace::native_tools::OrdinaryNativeHost::execution(temp.path())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        Arc::new(demi_core::ScriptedProvider::new(Duration::from_millis(1))),
        RuntimeConfig::default(),
        policy.clone(),
        host,
    )
    .await
    .unwrap();
    let mut app = App::with_native_policy(root.clone(), policy);
    app.selected_id = target.clone();
    app.attach_session(store.clone(), None);
    app.refresh(&client).await.unwrap();
    app.input = "/compact retain goals".into();
    submit_input(&mut app, &client).await.unwrap();
    assert!(app.status_error);
    assert!(app.status.contains(if mode == "ready" {
        "idle task"
    } else {
        "send input first"
    }));
    assert!(app.status.len() < 150);
    assert_eq!(app.input, "/compact retain goals");
    assert!(!app.conversation_active);
    assert_eq!(
        serde_json::to_value(store.snapshot(&target).await.unwrap()).unwrap(),
        before
    );
    assert!(store.invocations(&target, 0, 100).await.unwrap().is_empty());
    app.input = if mode == "ready" {
        "/resume".into()
    } else {
        "FRESH_INPUT_AFTER_COMPACT_REJECTION".into()
    };
    submit_input(&mut app, &client).await.unwrap();
    assert!(!app.status_error, "{}", app.status);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let view = store.snapshot(&target).await.unwrap();
            if view.agent.state == AgentState::Idle
                && view.messages.last().is_some_and(|m| {
                    m.role == "assistant"
                        && m.content.contains(if mode == "ready" {
                            "ACCEPTED_QUEUED_INPUT"
                        } else {
                            "FRESH_INPUT_AFTER_COMPACT_REJECTION"
                        })
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(store.invocations(&target, 0, 100).await.unwrap().len(), 1);
    runtime.shutdown().await.unwrap();
}
#[tokio::test]
async fn failed_maintenance_is_visible_without_fake_task_failure_and_new_input_still_runs() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            demi_core::Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    history(&store, &root).await;
    let temp = tempfile::tempdir().unwrap();
    let host = Arc::new(demi_workspace::native_tools::OrdinaryNativeHost::new());
    let policy = store
        .native_policy(
            &root,
            host.tools(),
            demi_workspace::native_tools::OrdinaryNativeHost::execution(temp.path())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        Arc::new(UnavailableSummary),
        RuntimeConfig::default(),
        policy.clone(),
        host,
    )
    .await
    .unwrap();
    let client = store.local_client();
    let mut app = App::with_native_policy(root.clone(), policy);
    app.attach_session(store.clone(), None);
    app.refresh(&client).await.unwrap();
    app.input = "/compact retain goals".into();
    submit_input(&mut app, &client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store.context_maintenance_failed(&root).await.unwrap() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    app.refresh(&client).await.unwrap();
    assert!(
        app.context_status
            .as_ref()
            .unwrap()
            .starts_with("Compaction failed")
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert!(!app.conversation_active);
    assert!(app.recovery.is_none());
    let ledger = store.invocations(&root, 0, 100).await.unwrap();
    assert_eq!(ledger.len(), 1);
    assert!(ledger[0].intent.id.starts_with("compact:"));
    assert_eq!(ledger[0].state, demi_core::InvocationState::Unknown);
    app.input = "fresh explicit input after failed summary".into();
    submit_input(&mut app, &client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store
                .snapshot(&root)
                .await
                .unwrap()
                .messages
                .last()
                .unwrap()
                .content
                == "fresh ordinary answer"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(store.invocations(&root, 0, 100).await.unwrap().len(), 2);
    runtime.shutdown().await.unwrap();
}
#[tokio::test]
async fn empty_compact_rejection_is_visible_and_new_input_runs_in_same_tui() {
    bounded_compact_rejection("empty").await;
}
#[tokio::test]
async fn inert_fork_compact_rejection_is_visible_and_new_input_runs_in_same_tui() {
    bounded_compact_rejection("fork").await;
}
#[tokio::test]
async fn ready_compact_rejection_preserves_accepted_input_for_tui_resume() {
    bounded_compact_rejection("ready").await;
}
