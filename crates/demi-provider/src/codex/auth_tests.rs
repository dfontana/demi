use super::*;
use crate::codex::fixture::{Reply, Server, json};
use serde_json::json;
use std::{
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
};

async fn finished(task: &mut LoginTask) -> LoginStatus {
    tokio::time::timeout(Duration::from_secs(2), task.join())
        .await
        .unwrap();
    task.status.borrow().clone()
}
fn saved(path: &Path, expires: i64) {
    prepare_cache(path).unwrap();
    fs::write(path, json!({"access_token":"fake-access-private", "refresh_token":"fake-refresh-private", "expires_at":expires, "account_id":"fake-account-private"}).to_string()).unwrap();
}
#[test]
fn private_path_modes_regular_files_and_redacted_debug() {
    assert_eq!(
        cache_path_from(Some(OsStr::new("/owned/state")), None).unwrap(),
        PathBuf::from("/owned/state/demi/auth/chatgpt.json")
    );
    assert_eq!(
        cache_path_from(
            Some(OsStr::new("relative")),
            Some(OsStr::new("/owned/home"))
        )
        .unwrap(),
        PathBuf::from("/owned/home/.local/state/demi/auth/chatgpt.json")
    );
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("demi/auth/chatgpt.json");
    prepare_cache(&path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(path.parent().unwrap()).unwrap().mode() & 0o777,
        0o700
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(prepare_cache(&path).is_err());
    fs::remove_file(&path).unwrap();
    let unrelated = temp.path().join("unrelated");
    fs::write(&unrelated, b"unchanged").unwrap();
    symlink(&unrelated, &path).unwrap();
    assert!(prepare_cache(&path).is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), b"unchanged");
    fs::remove_file(&path).unwrap();
    fs::hard_link(&unrelated, &path).unwrap();
    assert!(prepare_cache(&path).is_err());
    let status = LoginStatus::DeviceCode {
        verification_uri: "url".into(),
        user_code: "SECRET-CODE".into(),
    };
    assert!(!format!("{status:?}").contains("SECRET"));
    fs::remove_file(&path).unwrap();
    let unrelated_json = br#"{"unrelated":"preserve"}"#;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .unwrap()
        .write_all(unrelated_json)
        .unwrap();
    assert!(prepare_cache(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), unrelated_json);
    let untrusted = temp.path().join("writable-state");
    fs::create_dir(&untrusted).unwrap();
    fs::set_permissions(&untrusted, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(prepare_cache(&untrusted.join("demi/auth/chatgpt.json")).is_err());
}
#[tokio::test]
async fn no_cache_never_prompts_or_contacts_auth_on_ordinary_work() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = Server::new(vec![]).await;
    let auth = CodexAuth::for_tests(
        temp.path().join("demi/auth/chatgpt.json"),
        server.base.clone(),
    );
    assert!(
        !auth.path.exists(),
        "constructing does not inspect/create credentials"
    );
    assert!(auth.credential().await.is_err());
    assert!(auth.needs_login());
    assert!(
        tokio::time::timeout(Duration::from_millis(30), server.records.recv())
            .await
            .is_err()
    );
    server.shutdown().await;
}
#[tokio::test]
async fn rig_device_prompt_exchange_private_save_and_cached_reuse() {
    let temp = tempfile::tempdir().unwrap();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut server = Server::new(vec![
        json(json!({"device_auth_id":"private-device-id","user_code":"ABCD-EFGH","interval":0})),
        Reply::Json(403, "private-pending".into()),
        Reply::GatedJson(
            200,
            gate,
            json!({"authorization_code":"private-code","code_verifier":"private-verifier"})
                .to_string(),
        ),
        json(json!({"access_token":"new-private-access","refresh_token":"new-private-refresh"})),
    ])
    .await;
    let path = temp.path().join("demi/auth/chatgpt.json");
    let auth = CodexAuth::for_tests(path.clone(), server.base.clone());
    let mut login = auth.start_login();
    let mut saw_prompt = false;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            login.status.changed().await.unwrap();
            let status = login.status.borrow().clone();
            if let LoginStatus::DeviceCode {
                verification_uri,
                user_code,
            } = status
            {
                assert_eq!(verification_uri, "https://auth.openai.com/codex/device");
                assert_eq!(user_code, "ABCD-EFGH");
                saw_prompt = true;
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(saw_prompt);
    release.send(()).unwrap();
    assert!(matches!(finished(&mut login).await, LoginStatus::Success));
    assert_eq!(
        server.next().await.path,
        "/api/accounts/deviceauth/usercode"
    );
    assert_eq!(server.next().await.path, "/api/accounts/deviceauth/token");
    assert_eq!(server.next().await.path, "/api/accounts/deviceauth/token");
    assert!(
        String::from_utf8(server.next().await.body)
            .unwrap()
            .contains("code_verifier=private-verifier")
    );
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    // Rig marks opaque non-JWT fixture tokens expired. Supply a deterministic future
    // expiry to exercise saved-session use, without reading any environment credentials.
    saved(&path, i64::MAX);
    assert_eq!(
        auth.credential().await.unwrap().token,
        "fake-access-private"
    );
    let mut cached = auth.start_login();
    assert!(matches!(finished(&mut cached).await, LoginStatus::Success));
    assert!(
        tokio::time::timeout(Duration::from_millis(30), server.records.recv())
            .await
            .is_err()
    );
    server.shutdown().await;
}
#[tokio::test]
async fn cancel_and_errors_are_bounded_and_repeated_login_is_safe() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = Server::new(vec![
        json(json!({"device_auth_id":"private","user_code":"CODE-1234","interval":0})),
        Reply::Hold,
    ])
    .await;
    let auth = CodexAuth::for_tests(
        temp.path().join("demi/auth/chatgpt.json"),
        server.base.clone(),
    );
    let mut login = auth.start_login();
    server.next().await;
    server.next().await;
    login.cancel();
    login.join().await;
    assert!(login.is_finished());
    server.push(Reply::Json(400, "raw-secret-error-body".into()));
    let mut repeated = auth.start_login();
    assert!(matches!(finished(&mut repeated).await, LoginStatus::Failed));
    assert!(!format!("{:?}", *repeated.status.borrow()).contains("secret"));
    assert_eq!(fs::read_to_string(&auth.path).unwrap(), "{}");
    server.shutdown().await;
}
#[tokio::test]
async fn login_timeout_clears_device_poll_and_explicit_invalid_grant_can_reauthenticate() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = Server::new(vec![
        json(json!({"device_auth_id":"private", "user_code":"EXPIRE-1234","interval":0})),
        Reply::Hold,
    ])
    .await;
    let path = temp.path().join("demi/auth/chatgpt.json");
    let auth = CodexAuth::for_tests(path.clone(), server.base.clone());
    let mut login = auth.spawn_login(Duration::from_millis(200));
    server.next().await;
    server.next().await;
    assert!(matches!(finished(&mut login).await, LoginStatus::Expired));
    saved(&path, 0);
    server.push(Reply::Json(
        401,
        json!({"error":"invalid_grant","error_description":"private-upstream-description"})
            .to_string(),
    ));
    server.push(json(
        json!({"device_auth_id":"new-private", "user_code":"NEW-CODE","interval":0}),
    ));
    server.push(json(
        json!({"authorization_code":"code", "code_verifier":"verifier"}),
    ));
    server.push(json(
        json!({"access_token":"new-private-token", "refresh_token":"new-private-refresh"}),
    ));
    let mut login = auth.start_login();
    assert!(matches!(finished(&mut login).await, LoginStatus::Success));
    assert_eq!(server.next().await.path, "/oauth/token");
    assert_eq!(
        server.next().await.path,
        "/api/accounts/deviceauth/usercode"
    );
    assert!(!fs::read_to_string(&path).unwrap().contains("description"));
    server.shutdown().await;
}

#[tokio::test]
async fn explicit_login_does_not_expire_a_replacement_for_the_rejected_token() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = Server::new(vec![]).await;
    let path = temp.path().join("demi/auth/chatgpt.json");
    saved(&path, i64::MAX);
    let auth = CodexAuth::for_tests(path.clone(), server.base.clone());
    auth.require_login("fake-access-private").await;
    assert!(auth.needs_login());
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["access_token"] = json!("newer-private-access");
    let replacement = serde_json::to_vec(&record).unwrap();
    fs::write(&path, &replacement).unwrap();
    let mut login = auth.start_login();
    assert!(matches!(finished(&mut login).await, LoginStatus::Success));
    assert!(!auth.needs_login());
    assert_eq!(fs::read(&path).unwrap(), replacement);
    assert!(
        tokio::time::timeout(Duration::from_millis(30), server.records.recv())
            .await
            .is_err()
    );
    server.shutdown().await;
}

#[test]
fn rejected_expiry_adjustment_preserves_fields_and_refuses_unsafe_files() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("demi/auth/chatgpt.json");
    saved(&path, i64::MAX);
    let original = fs::read(&path).unwrap();
    expire_rejected(&path, "stale-private-access").unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    expire_rejected(&path, "fake-access-private").unwrap();
    let mut expected: serde_json::Value = serde_json::from_slice(&original).unwrap();
    expected["expires_at"] = json!(0);
    assert_eq!(read_cache(&path, false).unwrap().1, expected);
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(expire_rejected(&path, "fake-access-private").is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::remove_file(&path).unwrap();
    let unrelated = temp.path().join("unrelated");
    fs::write(&unrelated, &original).unwrap();
    symlink(&unrelated, &path).unwrap();
    assert!(expire_rejected(&path, "fake-access-private").is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), original);
}

#[tokio::test]
async fn refresh_is_serialized_across_models_and_errors_never_start_device_flow() {
    let temp = tempfile::tempdir().unwrap();
    // JWT exp = 4102444800 (2100); Rig extracts it, so the second waiter reuses it.
    let token = "x.eyJleHAiOjQxMDI0NDQ4MDB9.x";
    let mut server = Server::new(vec![json(
        json!({"access_token":token, "refresh_token":"rotated-private-refresh"}),
    )])
    .await;
    let path = temp.path().join("demi/auth/chatgpt.json");
    saved(&path, 0);
    let auth = CodexAuth::for_tests(path.clone(), server.base.clone());
    let (a, b) = tokio::join!(auth.credential(), auth.credential());
    assert_eq!(a.unwrap().token, token);
    assert_eq!(b.unwrap().token, token);
    let refresh = server.next().await;
    assert_eq!(refresh.path, "/oauth/token");
    assert!(
        String::from_utf8(refresh.body)
            .unwrap()
            .contains("grant_type=refresh_token")
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30), server.records.recv())
            .await
            .is_err()
    );
    saved(&path, 0);
    server.push(Reply::Json(401, "secret-refresh-failure".into()));
    assert!(auth.credential().await.is_err());
    assert_eq!(server.next().await.path, "/oauth/token");
    assert!(
        tokio::time::timeout(Duration::from_millis(30), server.records.recv())
            .await
            .is_err()
    );
    server.shutdown().await;
}
