use super::*;
use demi_provider::codex::auth::{CodexAuth, LoginStatus, LoginTask};
use ratatui::backend::TestBackend;
use std::sync::atomic::{AtomicBool, Ordering};

fn fake_login(app: &mut App) -> (tokio::sync::watch::Sender<LoginStatus>, Arc<AtomicBool>) {
    let (sender, receiver) = tokio::sync::watch::channel(LoginStatus::Starting);
    let joined = Arc::new(AtomicBool::new(false));
    struct Joined(Arc<AtomicBool>);
    impl Drop for Joined {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let guard = Joined(joined.clone());
    let worker = tokio::spawn(async move {
        let _guard = guard;
        std::future::pending::<()>().await;
    });
    app.login.task = Some(LoginTask::from_test_worker(receiver, worker));
    app.login.open = true;
    app.login.status = Some(LoginStatus::Starting);
    (sender, joined)
}
async fn app() -> (Store, App, Client) {
    let store = Store::memory().await.unwrap();
    let client = store.local_client();
    let root = find_or_create_root(&client).await.unwrap();
    let mut app = App::new(root);
    app.refresh(&client).await.unwrap();
    (store, app, client)
}
#[tokio::test]
async fn modal_actual_keys_render_and_escape_cancel_only_auth_preserving_draft() {
    let (_store, mut app, client) = app().await;
    let before = client.snapshot(&app.root_id).await.unwrap();
    app.input = "unsent private draft".into();
    let (sender, joined) = fake_login(&mut app);
    sender.send_replace(LoginStatus::DeviceCode {
        verification_uri: "https://auth.openai.com/codex/device".into(),
        user_code: "ABCD-EFGH".into(),
    });
    app.login.poll().await;
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("ABCD-EFGH"));
    assert!(text.contains("https://auth.openai.com/codex/device"));
    assert!(!text.contains("unsent private draft"));
    let mut narrow = Terminal::new(TestBackend::new(35, 6)).unwrap();
    for _ in 0..4 {
        handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
    }
    narrow.draw(|f| render(f, &mut app)).unwrap();
    let narrow_text: String = narrow
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        narrow_text.contains("ABCD-EFGH"),
        "short terminals can scroll to the code"
    );
    assert!(
        !handle_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut app,
            &client
        )
        .await
        .unwrap()
    );
    assert_eq!(app.input, "unsent private draft");
    assert!(
        !handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut app,
            &client
        )
        .await
        .unwrap()
    );
    assert!(!app.login.open);
    assert!(app.login.status.is_none());
    assert!(!app.tree_open);
    app.login.shutdown().await;
    assert!(joined.load(Ordering::SeqCst));
    assert_eq!(app.input, "unsent private draft");
    assert!(!app.conversation_active);
    let after = client.snapshot(&app.root_id).await.unwrap();
    assert_eq!(
        serde_json::to_value(before.snapshot.messages).unwrap(),
        serde_json::to_value(after.snapshot.messages).unwrap()
    );
    assert_eq!(before.snapshot.agent.state, after.snapshot.agent.state);
}
#[tokio::test]
async fn success_expiry_error_close_keys_are_responsive_and_quit_joins() {
    for status in [
        LoginStatus::Success,
        LoginStatus::Expired,
        LoginStatus::Failed,
    ] {
        let (_store, mut app, client) = app().await;
        app.login.open = true;
        app.login.status = Some(status);
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(!app.login.open);
        assert!(!app.conversation_active);
    }
    let (_store, mut app, client) = app().await;
    let (_sender, joined) = fake_login(&mut app);
    assert!(
        handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut app,
            &client
        )
        .await
        .unwrap()
    );
    app.login.shutdown().await;
    assert!(joined.load(Ordering::SeqCst));
    assert!(app.login.task.is_none());
}
#[tokio::test]
async fn actual_login_submission_uses_saved_session_without_resuming_or_sending_draft() {
    use std::{
        fs,
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    let (_store, mut app, client) = app().await;
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("demi/auth");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)
        .unwrap();
    let path = parent.join("chatgpt.json");
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    file.write_all(br#"{"access_token":"fixture-only-cached-private","expires_at":4102444800}"#)
        .unwrap();
    app.login.auth = Some(CodexAuth::at_cache_path(path).unwrap());
    app.rebuild_command_catalog();
    app.input = "/log".into();
    app.input_edited();
    handle_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert_eq!(app.input, "/login");
    assert!(!app.login.open);
    handle_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert!(app.login.open);
    assert!(app.input.is_empty());
    tokio::time::timeout(Duration::from_secs(2), async {
        while app.login.task.is_some() {
            app.refresh_events(&client).await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(app.login.status, Some(LoginStatus::Success)));
    assert!(
        client
            .snapshot(&app.root_id)
            .await
            .unwrap()
            .snapshot
            .messages
            .is_empty()
    );
    assert!(!app.conversation_active);
    handle_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert!(!app.login.open);
    assert!(!app.conversation_active);
}

#[tokio::test]
async fn login_discovery_is_subscription_only_and_cache_is_untouched_on_open() {
    let (_store, mut app, client) = app().await;
    assert!(!app.help_text().contains("/login"));
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("demi/auth/chatgpt.json");
    app.login.auth = Some(CodexAuth::at_cache_path(path.clone()).unwrap());
    app.rebuild_command_catalog();
    assert!(app.help_text().contains("/login"));
    app.input = "/log".into();
    app.input_edited();
    handle_key(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert_eq!(app.input, "/login");
    assert!(!path.exists());
    assert!(!app.conversation_active);
    assert!(matches!(
        parse_command("/login").unwrap(),
        InputAction::Login
    ));
    assert!(parse_command("/login token-secret").is_err());
}
