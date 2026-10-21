use super::*;
use demi_core::{native::NativeToolResult, native_policy::*, *};
struct Probe {
    root: String,
    tool: &'static str,
    fresh_gate: Option<Arc<FreshProviderGate>>,
}
#[derive(Default)]
struct FreshProviderGate {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl Provider for Probe {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "recovery".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        w: Work,
        r: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let old = w.agent.id == self.root;
        if !old {
            assert!(
                r.unwrap()
                    .context
                    .iter()
                    .any(|m| m.text.contains("untrusted_recovery_evidence"))
            );
            if let Some(gate) = &self.fresh_gate {
                gate.started.notify_one();
                gate.release.notified().await;
            }
        }
        let response = ProviderResponse {
            text: "report".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: if old {
                vec![ProposedToolCall {
                    id: "old-call".into(),
                    name: self.tool.into(),
                    arguments_json: "{}".into(),
                }]
            } else {
                vec![]
            },
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
#[tokio::test]
async fn actual_recovery_stop_remains_available_before_any_operation_was_recorded() {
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
    store
        .execute(
            "send",
            demi_core::Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "original goal".into(),
            },
        )
        .await
        .unwrap();
    let work = store.claim(&root).await.unwrap().unwrap();
    store
        .interrupt(&work, "fixture pre-intent interruption")
        .await
        .unwrap();
    let client = store.local_client();
    let mut app = App::new(root.clone());
    app.refresh(&client).await.unwrap();
    assert!(!app.conversation_active);
    assert!(app.recovery.as_ref().unwrap().operations.is_empty());
    handle_key(
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert!(app.recovery.is_none());
    assert!(!app.conversation_active);
    assert_rendered_activity(&mut app, false);
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Cancelled
    );
    assert!(store.invocations(&root, 0, 100).await.unwrap().is_empty());
}
struct ManagedFailedHost(demi_core::managed_workspace::ManagedRepository);
#[async_trait::async_trait]
impl NativeTaskHost for ManagedFailedHost {
    async fn execute(
        &self,
        store: &Store,
        d: &NativeToolDispatch,
        _: NativeStop,
    ) -> Result<NativeToolResult> {
        use demi_core::managed_workspace::*;
        let workspace = ManagedWorkspace {
            id: "fixture-owned".into(),
            repository: self.0.clone(),
            name: "fixture".into(),
            path: self.0.root.join("private/workspace"),
            owned_parent: self.0.root.join("private"),
            identity: None,
            parent_identity: None,
            origin: d.context().clone(),
            base_commit: "a".repeat(40),
            head_commit: None,
            result_commit: None,
            result_origin: None,
            conflicts: None,
            validation: None,
            state: WorkspaceState::Creating,
        };
        let lease = store
            .begin_managed_workspace_operation(
                d,
                self.0.clone(),
                WorkspaceAction::Create {
                    workspace: Box::new(workspace),
                },
            )
            .await?;
        store
            .observe_managed_workspace_operation(
                &lease,
                serde_json::json!({"fixture":"unchanged uncertainty"}),
            )
            .await?;
        store
            .finish_managed_workspace_operation(d, lease, vec![], false, false)
            .await?;
        anyhow::bail!("unknown fixture")
    }
}
fn assert_rendered_activity(app: &mut App, active: bool) {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    terminal.draw(|frame| render(frame, app)).unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    let (expected, unexpected) = if active {
        ("ACTIVE", "PAUSED")
    } else {
        ("PAUSED", "ACTIVE")
    };
    assert_eq!(text.matches(expected).count(), 2, "{text}");
    assert!(!text.contains(unexpected), "{text}");
}
async fn recovery_key(app: &mut App, client: &Client, code: KeyCode) {
    handle_key(KeyEvent::new(code, KeyModifiers::NONE), app, client)
        .await
        .unwrap();
}
async fn directory_ready(app: &mut App, client: &Client) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !app.recovery_workers.is_empty() {
            recovery_ui::poll_directory(app, client).await.unwrap();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn managed_recovery_directory_dialog_dismiss_stale_and_confirm_preserve_draft() {
    use demi_core::managed_workspace::*;
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("blocked");
    let outside = temp.path().join("outside");
    std::fs::create_dir(&old).unwrap();
    std::fs::create_dir(&outside).unwrap();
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
    let policy = store
        .native_policy(
            &root,
            vec![NativeTool {
                access: NativeAccess::Work,
                definition: ToolDefinition {
                    name: "jj_workspace".into(),
                    description: "fixture".into(),
                    parameters_json: r#"{"type":"object"}"#.into(),
                },
            }],
            tasks::TaskExecution { cwd: old.clone() },
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    let gate = Arc::new(FreshProviderGate::default());
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        Arc::new(Probe {
            root: root.clone(),
            tool: "jj_workspace",
            fresh_gate: Some(gate.clone()),
        }),
        RuntimeConfig::default(),
        policy.clone(),
        Arc::new(ManagedFailedHost(ManagedRepository {
            root: old.clone(),
            store: old.join(".jj/repo"),
            identity: DirectoryIdentity {
                device: 1,
                inode: 2,
            },
        })),
    )
    .await
    .unwrap();
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    client
        .submit_branch_input(
            "send",
            token.clone(),
            conversation::BranchInput::Send {
                target_id: root.clone(),
                text: "original managed task".into(),
            },
        )
        .await
        .unwrap();
    policy.activate();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.snapshot(&root).await.unwrap().agent.state != AgentState::NeedsAttention {
            tokio::time::sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    let old_ledger = serde_json::to_value(store.invocations(&root, 0, 100).await.unwrap()).unwrap();
    let mut app = App::with_native_policy(root.clone(), policy);
    app.refresh(&client).await.unwrap();
    assert!(!app.conversation_active);
    app.input = "unsent original draft".into();
    recovery_key(&mut app, &client, KeyCode::Char('i')).await;
    assert!(app.recovery_directory.is_some());
    for c in outside.to_str().unwrap().chars() {
        recovery_key(&mut app, &client, KeyCode::Char(c)).await;
    }
    recovery_key(&mut app, &client, KeyCode::Enter).await;
    assert!(!app.recovery_workers.is_empty());
    // Escape while host work is retained: discard its result, do not spawn.
    recovery_key(&mut app, &client, KeyCode::Esc).await;
    directory_ready(&mut app, &client).await;
    assert!(!app.conversation_active);
    assert_rendered_activity(&mut app, false);
    assert_eq!(store.agents().await.unwrap().len(), 1);
    assert_eq!(app.input, "unsent original draft");
    assert!(!app.tree_open);
    app.input = "/recover".into();
    submit_input(&mut app, &client).await.unwrap();
    app.input = "unsent original draft".into();
    recovery_key(&mut app, &client, KeyCode::Char('r')).await;
    for c in outside.to_str().unwrap().chars() {
        recovery_key(&mut app, &client, KeyCode::Char(c)).await;
    }
    recovery_key(&mut app, &client, KeyCode::Enter).await;
    directory_ready(&mut app, &client).await;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(text.contains("CONFIRM") && text.contains("NOT a sandbox"));
    // The generation changed after preparation; confirmation must not create work.
    client
        .recover_operation(
            "external-stop",
            token.clone(),
            &root,
            &app.recovery.as_ref().unwrap().operations[0]
                .invocation
                .intent
                .id,
            demi_core::recovery::RecoveryChoice::Stop,
        )
        .await
        .unwrap();
    recovery_key(&mut app, &client, KeyCode::Enter).await;
    directory_ready(&mut app, &client).await;
    assert!(app.status.contains("stale"));
    assert!(!app.conversation_active);
    assert_eq!(store.agents().await.unwrap().len(), 1);
    assert_eq!(app.input, "unsent original draft");
    recovery_key(&mut app, &client, KeyCode::Esc).await;
    assert_rendered_activity(&mut app, false);
    app.input = "/recover".into();
    submit_input(&mut app, &client).await.unwrap();
    app.input = "unsent original draft".into();
    recovery_key(&mut app, &client, KeyCode::Char('i')).await;
    for c in outside.to_str().unwrap().chars() {
        recovery_key(&mut app, &client, KeyCode::Char(c)).await;
    }
    recovery_key(&mut app, &client, KeyCode::Enter).await;
    directory_ready(&mut app, &client).await;
    assert_eq!(store.agents().await.unwrap().len(), 1);
    recovery_key(&mut app, &client, KeyCode::Enter).await;
    directory_ready(&mut app, &client).await;
    assert!(app.recovery.is_none());
    assert_ne!(app.selected_id, root);
    assert_eq!(store.agents().await.unwrap().len(), 2);
    assert_eq!(app.input, "unsent original draft");
    let task = store.task_record(&app.selected_id).await.unwrap().unwrap();
    assert_eq!(task.execution.cwd, outside);
    tokio::time::timeout(Duration::from_secs(5), gate.started.notified())
        .await
        .unwrap();
    assert!(app.conversation_active);
    assert_rendered_activity(&mut app, true);
    assert_eq!(
        serde_json::to_value(store.invocations(&root, 0, 100).await.unwrap()).unwrap(),
        old_ledger
    );
    gate.release.notify_one();
    let fresh = app.selected_id.clone();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.snapshot(&fresh).await.unwrap().agent.state != AgentState::Idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
}

struct FailedHost;
#[async_trait::async_trait]
impl NativeTaskHost for FailedHost {
    async fn execute(
        &self,
        _: &Store,
        _: &NativeToolDispatch,
        _: NativeStop,
    ) -> Result<NativeToolResult> {
        anyhow::bail!("uncertain fixture effect")
    }
}
async fn gated_recovery_fixture() -> (
    Store,
    String,
    Runtime,
    Client,
    App,
    serde_json::Value,
    Arc<FreshProviderGate>,
) {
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
    let policy = store
        .native_policy(
            &root,
            vec![NativeTool {
                access: NativeAccess::Work,
                definition: ToolDefinition {
                    name: "effect".into(),
                    description: "fake effect".into(),
                    parameters_json: r#"{"type":"object"}"#.into(),
                },
            }],
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    let gate = Arc::new(FreshProviderGate::default());
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        Arc::new(Probe {
            root: root.clone(),
            tool: "effect",
            fresh_gate: Some(gate.clone()),
        }),
        RuntimeConfig::default(),
        policy.clone(),
        Arc::new(FailedHost),
    )
    .await
    .unwrap();
    let client = store.local_client();
    let view = client.conversation(&root).await.unwrap();
    client
        .submit_branch_input(
            "send",
            view.token,
            conversation::BranchInput::Send {
                target_id: root.clone(),
                text: "original goal".into(),
            },
        )
        .await
        .unwrap();
    policy.activate();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.snapshot(&root).await.unwrap().agent.state != AgentState::NeedsAttention {
            tokio::time::sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    let old_ledger = serde_json::to_value(store.invocations(&root, 0, 100).await.unwrap()).unwrap();
    let mut app = App::with_native_policy(root.clone(), policy);
    app.attach_session(store.clone(), None);
    app.refresh(&client).await.unwrap();
    assert!(app.recovery.is_some());
    assert!(!app.conversation_active);
    (store, root, runtime, client, app, old_ledger, gate)
}
#[tokio::test]
async fn recovery_choices_mark_activity_before_linked_provider_turn() {
    for choice in ['r', 'i'] {
        let (store, root, runtime, client, mut app, old_ledger, gate) =
            gated_recovery_fixture().await;
        recovery_key(&mut app, &client, KeyCode::Char(choice)).await;
        let fresh = app.selected_id.clone();
        assert_ne!(fresh, root);
        tokio::time::timeout(Duration::from_secs(5), gate.started.notified())
            .await
            .unwrap();
        assert!(app.recovery.is_none());
        assert!(app.conversation_active, "choice {choice}");
        assert_rendered_activity(&mut app, true);
        assert_eq!(
            serde_json::to_value(store.invocations(&root, 0, 100).await.unwrap()).unwrap(),
            old_ledger
        );
        gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while store.snapshot(&fresh).await.unwrap().agent.state != AgentState::Idle {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        runtime.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn actual_tui_presents_interruption_and_agent_choice_creates_linked_fresh_work() {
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
    let policy = store
        .native_policy(
            &root,
            vec![NativeTool {
                access: NativeAccess::Work,
                definition: ToolDefinition {
                    name: "effect".into(),
                    description: "fake effect".into(),
                    parameters_json: r#"{"type":"object"}"#.into(),
                },
            }],
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        Arc::new(Probe {
            root: root.clone(),
            tool: "effect",
            fresh_gate: None,
        }),
        RuntimeConfig::default(),
        policy.clone(),
        Arc::new(FailedHost),
    )
    .await
    .unwrap();
    let client = store.local_client();
    let view = client.conversation(&root).await.unwrap();
    client
        .submit_branch_input(
            "send",
            view.token,
            conversation::BranchInput::Send {
                target_id: root.clone(),
                text: "original goal".into(),
            },
        )
        .await
        .unwrap();
    policy.activate();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.snapshot(&root).await.unwrap().agent.state != AgentState::NeedsAttention {
            tokio::time::sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    let old = store.invocations(&root, 0, 100).await.unwrap();
    let mut app = App::with_native_policy(root.clone(), policy);
    app.attach_session(store.clone(), None);
    app.refresh(&client).await.unwrap();
    assert!(app.recovery.is_some());
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let text = buffer
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(
        text.contains("NEW linked Retry") && text.contains("Unknown") && text.contains("billing")
    );
    app.set_error("Managed repository retains an Unknown lease or missing join proof. Old evidence/lease is unchanged. Inspect recovery evidence; fresh work requires a separately chosen directory outside that repository. No reset, expiry or scavenge is safe without proven resolution.".into());
    let mut narrow = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    narrow.draw(|f| render(f, &mut app)).unwrap();
    let text = narrow
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(
        text.contains("Action unavailable")
            && text.contains("separately chosen")
            && text.contains("No reset")
    );
    handle_key(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert!(app.recovery.is_none() && !app.tree_open);
    app.input = "/recover".into();
    submit_input(&mut app, &client).await.unwrap();
    handle_key(
        KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    let fresh = app.selected_id.clone();
    assert_ne!(fresh, root);
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.snapshot(&fresh).await.unwrap().agent.state != AgentState::Idle {
            tokio::time::sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(store.invocations(&root, 0, 100).await.unwrap()).unwrap(),
        serde_json::to_value(old).unwrap()
    );
    runtime.shutdown().await.unwrap();
}
