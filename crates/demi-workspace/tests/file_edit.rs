#![cfg(target_os = "linux")]
use demi_core::{
    ApprovalDecision, ApprovalRequest, Command, EffectKind, InvocationState, RunAuthority, Store,
};
use demi_workspace::{
    file_edit::{self, FileReplacement},
    readonly::{Data, Request},
    registration,
};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};
use tokio::time::{sleep, timeout};

fn proposal(id: &str, path: &str, replacement: &[u8]) -> FileReplacement {
    FileReplacement {
        invocation_id: id.into(),
        path: path.into(),
        replacement: replacement.into(),
    }
}
async fn fixture() -> (tempfile::TempDir, PathBuf, Store, String, RunAuthority) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    let store = Store::open(&temp.path().join("store.sqlite"))
        .await
        .unwrap();
    let reg = registration::register(&store, &root, vec!["ignored".into()])
        .await
        .unwrap();
    let agent = store
        .execute(
            "preflight-agent",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "preflight-send",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "fixture".into(),
            },
        )
        .await
        .unwrap();
    let (_, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
    (temp, root, store, reg.scope, authority)
}
async fn edit(
    store: &Store,
    scope: &str,
    id: &str,
    path: &str,
    replacement: &[u8],
) -> ApprovalRequest {
    file_edit::preflight(store, scope, proposal(id, path, replacement))
        .await
        .unwrap()
}
fn unchanged(root: &Path, path: &str, expected: &[u8]) {
    assert_eq!(fs::read(root.join(path)).unwrap(), expected);
}
async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                result => return result.unwrap(),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn exact_bytes_diff_and_inert_core_gate_across_reopen() {
    let (temp, root, store, scope, prep_authority) = fixture().await;
    let before = b"line\n\tquote \"\\\r\0end";
    let after = b"new\n\r\t\0!\x7f";
    fs::write(root.join("file.txt"), before).unwrap();
    let request = edit(
        &store,
        &scope,
        "a completely arbitrary id",
        "file.txt",
        after,
    )
    .await;
    assert_eq!(request.kind, EffectKind::Write);
    assert_eq!(request.scope, scope);
    assert!(serde_json::to_vec(&request).unwrap().len() <= file_edit::MAX_APPROVAL_BYTES);
    let view = file_edit::inspect(&request).unwrap();
    assert_eq!(view.before, before);
    assert_eq!(view.replacement, after);
    assert_eq!(
        view.diff,
        "--- \"file.txt\"\n+++ \"file.txt\"\n-\"line\\n\\tquote \\\"\\\\\\r\\u0000end\"\n+\"new\\n\\r\\t\\u0000!\\u007f\"\n"
    );
    store
        .prepare_approval(&prep_authority, request.clone())
        .await
        .unwrap();
    assert_eq!(file_edit::revalidate(&store, &request).await.unwrap(), view);
    fs::write(root.join("uni☃.txt"), "before\u{202e}☃").unwrap();
    let unicode = edit(
        &store,
        &scope,
        "unicode",
        "uni☃.txt",
        "after\u{200b}😀".as_bytes(),
    )
    .await;
    let text = file_edit::inspect(&unicode).unwrap().diff;
    assert!(text.contains("uni\\u2603.txt"));
    assert!(text.contains("before\\u202e\\u2603"));
    assert!(text.contains("after\\u200b\\ud83d\\ude00"));
    assert!(text.is_ascii());
    let agent = store
        .execute(
            "preflight-agent",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let authority = prep_authority;
    // The registered read scope is not a write grant. A separate effect grant
    // is necessary even for a perfectly revalidated preflight.
    store
        .set_workspace_grant(&agent, Some(&scope))
        .await
        .unwrap();
    store
        .prepare_approval(&authority, request.clone())
        .await
        .unwrap();
    assert!(
        store
            .decide_approval(
                &authority,
                &request.invocation_id,
                ApprovalDecision::Approved
            )
            .await
            .is_err()
    );
    store
        .set_effect_grant(&agent, EffectKind::Write, Some(&scope))
        .await
        .unwrap();
    // An absent-at-preparation grant stays unusable, even after adding one.
    assert!(
        store
            .decide_approval(
                &authority,
                &request.invocation_id,
                ApprovalDecision::Approved
            )
            .await
            .is_err()
    );
    let mut granted = request.clone();
    granted.invocation_id = "fresh id not a naming convention".into();
    store
        .prepare_approval(&authority, granted.clone())
        .await
        .unwrap();
    assert!(
        store
            .start_approved_effect(&authority, &granted)
            .await
            .unwrap()
            .is_none()
    );
    store
        .decide_approval(
            &authority,
            &granted.invocation_id,
            ApprovalDecision::Approved,
        )
        .await
        .unwrap();
    let dispatch = store
        .start_approved_effect(&authority, &granted)
        .await
        .unwrap()
        .unwrap();
    assert!(store.complete_approved_effect(&dispatch).await.unwrap());
    unchanged(&root, "file.txt", before);
    let db = temp.path().join("store.sqlite");
    drop(dispatch);
    drop(authority);
    drop(store);
    let store = reopen(&db).await;
    assert_eq!(
        store
            .approval(&granted.invocation_id)
            .await
            .unwrap()
            .request,
        granted
    );
    assert_eq!(file_edit::revalidate(&store, &granted).await.unwrap(), view);
    unchanged(&root, "file.txt", before);
}

#[tokio::test]
async fn raw_before_state_is_never_the_redacted_read_result() {
    let (_temp, root, store, scope, authority) = fixture().await;
    fs::write(root.join("f"), b"token=owner-only-before\n").unwrap();
    let cap = registration::reconstruct(&store, &scope).await.unwrap();
    assert_eq!(
        cap.execute(
            "read",
            Request::ReadFile {
                path: "f".into(),
                max_bytes: 512
            },
            &AtomicBool::new(false)
        )
        .unwrap()
        .data,
        Data::Text {
            text: "[REDACTED SENSITIVE LINE]\n".into()
        }
    );
    let request = edit(&store, &scope, "redaction-not-before", "f", b"ordinary\n").await;
    store
        .prepare_approval(&authority, request.clone())
        .await
        .unwrap();
    let review = file_edit::revalidate(&store, &request).await.unwrap();
    assert_eq!(review.before, b"token=owner-only-before\n");
    assert!(review.diff.contains("token=owner-only-before"));
    unchanged(&root, "f", b"token=owner-only-before\n");
}

#[tokio::test]
async fn malformed_and_exact_request_mutations_fail_closed() {
    let (_temp, root, store, scope, authority) = fixture().await;
    fs::write(root.join("f"), b"one").unwrap();
    fs::write(root.join("empty"), b"").unwrap();
    assert!(
        file_edit::preflight(&store, &scope, proposal("empty", "empty", b"two"))
            .await
            .is_err()
    );
    let r = edit(&store, &scope, "any/id", "f", b"two").await;
    store.prepare_approval(&authority, r.clone()).await.unwrap();
    for mut changed in [
        {
            let mut x = r.clone();
            x.invocation_id.push('!');
            x
        },
        {
            let mut x = r.clone();
            x.kind = EffectKind::Process;
            x
        },
        {
            let mut x = r.clone();
            x.operation.push('!');
            x
        },
        {
            let mut x = r.clone();
            x.target = "other".into();
            x
        },
        {
            let mut x = r.clone();
            x.version.push('!');
            x
        },
        {
            let mut x = r.clone();
            x.scope.push('!');
            x
        },
    ] {
        assert!(file_edit::revalidate(&store, &changed).await.is_err());
        changed.parameters.push(b' ');
        assert!(file_edit::inspect(&changed).is_err());
    }
    // Canonically encoded, internally consistent changes must still match the
    // immutable approval row; decoding alone is not the exact-operation gate.
    fs::write(root.join("other"), b"one").unwrap();
    for changed in [
        edit(&store, &scope, "any/id", "f", b"three").await,
        edit(&store, &scope, "any/id", "other", b"two").await,
    ] {
        assert!(file_edit::inspect(&changed).is_ok());
        assert!(file_edit::revalidate(&store, &changed).await.is_err());
    }
    fs::write(root.join("f"), b"foo").unwrap();
    let coherent_change = edit(&store, &scope, "any/id", "f", b"two").await;
    assert!(file_edit::inspect(&coherent_change).is_ok());
    assert!(
        file_edit::revalidate(&store, &coherent_change)
            .await
            .is_err()
    ); // immutable core row
    fs::write(root.join("f"), b"one").unwrap();
    let v: serde_json::Value = serde_json::from_slice(&r.parameters).unwrap();
    for key in [
        "before",
        "replacement",
        "identity",
        "diff",
        "registration_root",
        "registration_descriptor",
    ] {
        let mut x = v.clone();
        match key {
            "before" | "replacement" => x[key][0] = 0.into(),
            "identity" => x[key]["mode"] = 0.into(),
            _ => x[key] = "forged".into(),
        }
        let changed = ApprovalRequest {
            parameters: serde_json::to_vec(&x).unwrap(),
            ..r.clone()
        };
        assert!(
            file_edit::revalidate(&store, &changed).await.is_err(),
            "field {key}"
        );
    }
    let mut extra = v.clone();
    extra["extra"] = 1.into();
    assert!(
        file_edit::inspect(&ApprovalRequest {
            parameters: serde_json::to_vec(&extra).unwrap(),
            ..r.clone()
        })
        .is_err()
    );
    assert!(
        file_edit::inspect(&ApprovalRequest {
            parameters: [r.parameters.as_slice(), b" "].concat(),
            ..r.clone()
        })
        .is_err()
    );
    assert!(
        file_edit::preflight(&store, "unknown scope", proposal("x", "f", b"two"))
            .await
            .is_err()
    );
    for path in [
        "",
        "f/..",
        "../f",
        "/f",
        "./f",
        "f\\x",
        "f%20",
        "f:0",
        "f\0",
        "f//x",
        "missing",
        "nested/missing",
        "f/",
    ] {
        assert!(
            file_edit::preflight(&store, &scope, proposal("x", path, b"two"))
                .await
                .is_err(),
            "path {path:?}"
        );
    }
    for bytes in [b"".as_slice(), b"\xff", b"one", &vec![b'x'; 513]] {
        assert!(
            file_edit::preflight(&store, &scope, proposal("x", "f", bytes))
                .await
                .is_err()
        );
    }
    let escaped = file_edit::preflight(&store, &scope, proposal("x", "f", &vec![b'\0'; 256]))
        .await
        .unwrap();
    assert!(serde_json::to_vec(&escaped).unwrap().len() <= file_edit::MAX_APPROVAL_BYTES);
    assert!(
        file_edit::preflight(&store, &scope, proposal("x", &"x".repeat(129), b"two"))
            .await
            .is_err()
    );
    assert!(
        file_edit::preflight(&store, &scope, proposal(&"x".repeat(129), "f", b"two"))
            .await
            .is_err()
    );
    let max = vec![b'x'; 512];
    assert!(
        file_edit::preflight(&store, &scope, proposal("x", "f", &max))
            .await
            .is_ok()
    );
    fs::write(root.join("f"), vec![b'\0'; 512]).unwrap();
    let mut changed = vec![b'\0'; 512];
    changed[0] = b'\x01';
    assert!(
        file_edit::preflight(&store, &scope, proposal("x", "f", &changed))
            .await
            .is_err()
    ); // both escaped sides exceed 16 KiB
    fs::write(root.join("f"), vec![b'x'; 513]).unwrap();
    assert!(file_edit::revalidate(&store, &r).await.is_err());
    unchanged(&root, "f", &vec![b'x'; 513]);
}

#[tokio::test]
async fn names_match_the_public_approval_field_contract() {
    let (_temp, root, store, scope, authority) = fixture().await;
    fs::write(root.join("f"), b"one").unwrap();
    for id in ["", " ", "\u{2003}", "id\u{0085}", "id\n"] {
        assert!(
            file_edit::preflight(&store, &scope, proposal(id, "f", b"two"))
                .await
                .is_err(),
            "invalid id {id:?}"
        );
    }
    for path in [" ", "\u{2003}", "f\u{0085}", "f\u{009f}"] {
        fs::write(root.join(path), b"one").unwrap();
        assert!(
            file_edit::preflight(&store, &scope, proposal("id", path, b"two"))
                .await
                .is_err(),
            "invalid target {path:?}"
        );
    }
    for (id, path) in [(" arbitrary / id ", " spaced file "), ("雪", "雪.txt")] {
        fs::write(root.join(path), b"one").unwrap();
        let request = edit(&store, &scope, id, path, b"two").await;
        assert!(file_edit::inspect(&request).is_ok());
        store
            .prepare_approval(&authority, request.clone())
            .await
            .unwrap();
        assert!(file_edit::revalidate(&store, &request).await.is_ok());
        for invalid in ["", " ", "\u{2003}", "field\u{0085}"] {
            let mut changed = request.clone();
            changed.invocation_id = invalid.into();
            assert!(file_edit::inspect(&changed).is_err());
            changed = request.clone();
            changed.scope = invalid.into();
            assert!(file_edit::inspect(&changed).is_err());
        }
    }
}

#[tokio::test]
async fn policy_versions_protected_ignored_nested_and_bad_rules() {
    let (_temp, root, store, scope, authority) = fixture().await;
    fs::create_dir(root.join("ignored")).unwrap();
    fs::write(root.join("ignored/f"), b"one").unwrap();
    fs::create_dir(root.join("nested")).unwrap();
    fs::write(root.join("nested/f"), b"one").unwrap();
    fs::write(root.join(".gitignore"), b"nested/f\nignored/f\n").unwrap();
    fs::write(root.join("nested/.gitignore"), b"!f\n").unwrap();
    let original = store.registered_workspace(&scope).await.unwrap();
    let mut desc: serde_json::Value = serde_json::from_str(&original.descriptor).unwrap();
    desc["version"] = 1.into();
    let old = store
        .register_workspace(&original.root, &desc.to_string())
        .await
        .unwrap();
    assert!(
        file_edit::preflight(&store, &scope, proposal("v2", "nested/f", b"two"))
            .await
            .is_ok()
    ); // nested negation
    fs::write(root.join(".gitignore"), b"nested/\n").unwrap();
    assert!(
        file_edit::preflight(&store, &scope, proposal("v2", "nested/f", b"two"))
            .await
            .is_err()
    ); // excluded parent
    assert!(
        file_edit::preflight(&store, &old.scope, proposal("v1", "nested/f", b"two"))
            .await
            .is_ok()
    );
    assert!(
        file_edit::preflight(&store, &old.scope, proposal("v1", "ignored/f", b"two"))
            .await
            .is_err()
    );
    assert!(
        file_edit::preflight(&store, &scope, proposal("v2", "ignored/f", b"two"))
            .await
            .is_err()
    );
    for name in [
        ".gitignore",
        "target/f",
        "credentials.txt",
        "key.pem",
        "nested/.private",
    ] {
        assert!(
            file_edit::preflight(&store, &scope, proposal("x", name, b"two"))
                .await
                .is_err()
        );
    }
    fs::write(root.join(".gitignore"), b"[malformed\n").unwrap();
    assert!(
        file_edit::preflight(&store, &scope, proposal("x", "nested/f", b"two"))
            .await
            .is_err()
    );
    assert!(
        file_edit::preflight(&store, &old.scope, proposal("x", "nested/f", b"two"))
            .await
            .is_ok()
    );
    fs::write(root.join(".gitignore"), b"").unwrap();
    let r = edit(&store, &scope, "fresh", "nested/f", b"two").await;
    store.prepare_approval(&authority, r.clone()).await.unwrap();
    fs::write(root.join("nested/.gitignore"), b"f\n").unwrap();
    assert!(file_edit::revalidate(&store, &r).await.is_err());
}

#[tokio::test]
async fn changed_target_identity_mode_and_root_fail_before_effect() {
    let (temp, root, store, scope, prep_authority) = fixture().await;
    let path = root.join("f");
    fs::write(&path, b"one").unwrap();
    let r = edit(&store, &scope, "f", "f", b"two").await;
    store
        .prepare_approval(&prep_authority, r.clone())
        .await
        .unwrap();
    fs::write(&path, b"other").unwrap();
    assert!(file_edit::revalidate(&store, &r).await.is_err());
    fs::write(&path, b"one").unwrap();
    // Same bytes at a new inode are insufficient.
    fs::rename(&path, root.join("old")).unwrap();
    fs::write(&path, b"one").unwrap();
    assert!(file_edit::revalidate(&store, &r).await.is_err());
    let r = edit(&store, &scope, "mode", "f", b"two").await;
    store
        .prepare_approval(&prep_authority, r.clone())
        .await
        .unwrap();
    let original = fs::metadata(&path).unwrap().permissions().mode();
    fs::set_permissions(&path, fs::Permissions::from_mode(original ^ 0o100)).unwrap();
    assert!(file_edit::revalidate(&store, &r).await.is_err());
    fs::remove_file(&path).unwrap();
    assert!(file_edit::revalidate(&store, &r).await.is_err());
    symlink("old", &path).unwrap(); // identical bytes behind a link are still denied
    assert!(file_edit::revalidate(&store, &r).await.is_err());
    fs::remove_file(&path).unwrap();
    let moved = temp.path().join("moved");
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(&path, b"one").unwrap();
    assert!(file_edit::revalidate(&store, &r).await.is_err());
    unchanged(&root, "f", b"one");
}

#[tokio::test]
async fn symlink_hardlink_and_special_targets_are_never_read_for_edit() {
    let (_temp, root, store, scope, _authority) = fixture().await;
    fs::write(root.join("real"), b"one").unwrap();
    symlink("real", root.join("link")).unwrap();
    fs::hard_link(root.join("real"), root.join("hard")).unwrap();
    fs::create_dir(root.join("directory")).unwrap();
    symlink("directory", root.join("parent")).unwrap();
    let fifo = root.join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    for name in [
        "real",
        "hard",
        "link",
        "fifo",
        "directory",
        "parent/absent",
        "absent",
    ] {
        assert!(
            file_edit::preflight(&store, &scope, proposal("x", name, b"two"))
                .await
                .is_err(),
            "{name}"
        );
    }
    unchanged(&root, "real", b"one");
}

#[tokio::test]
async fn cancellation_and_revocation_leave_files_unchanged() {
    let (_temp, root, store, scope, prep_authority) = fixture().await;
    fs::write(root.join("f"), b"before").unwrap();
    let id = store
        .execute(
            "preflight-agent",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let authority = prep_authority;
    store
        .set_effect_grant(&id, EffectKind::Write, Some(&scope))
        .await
        .unwrap();
    let r = edit(&store, &scope, "run-id", "f", b"after").await;
    store.prepare_approval(&authority, r.clone()).await.unwrap();
    store
        .decide_approval(&authority, &r.invocation_id, ApprovalDecision::Approved)
        .await
        .unwrap();
    store
        .set_effect_grant(&id, EffectKind::Write, None)
        .await
        .unwrap();
    assert!(store.start_approved_effect(&authority, &r).await.is_err());
    unchanged(&root, "f", b"before");
    store
        .execute("cancel", Command::Cancel { target_id: id })
        .await
        .unwrap();
    assert_eq!(
        store
            .approval(&r.invocation_id)
            .await
            .unwrap()
            .invocation_state,
        InvocationState::Cancelled
    );
    assert!(file_edit::revalidate(&store, &r).await.is_ok()); // observation != authorization
    unchanged(&root, "f", b"before");
}
