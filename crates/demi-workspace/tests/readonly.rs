#![cfg(target_os = "linux")]
use demi_workspace::{
    Workspace,
    readonly::{Data, Error, ReadOnly, Request},
};
use std::{fs, sync::atomic::AtomicBool};

fn call(tools: &ReadOnly, request: Request) -> Result<demi_workspace::readonly::Reply, Error> {
    tools.execute("fixture:invocation-1", request, &AtomicBool::new(false))
}
fn read(path: &str) -> Request {
    Request::ReadFile {
        path: path.into(),
        max_bytes: 4096,
    }
}
fn list(path: &str, max_depth: usize) -> Request {
    Request::ListFiles {
        path: path.into(),
        max_depth,
    }
}

#[test]
fn confined_list_filters_symlinks_special_files_and_rechecks_directory_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("workspace");
    let outside = temp.path().join("outside");
    fs::create_dir(&path).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::create_dir(path.join("src")).unwrap();
    fs::write(path.join("src/lib.rs"), "safe").unwrap();
    fs::write(outside.join("secret"), "outside").unwrap();
    std::os::unix::fs::symlink(&outside, path.join("link")).unwrap();
    rustix::fs::mkfifoat(rustix::fs::CWD, path.join("fifo"), rustix::fs::Mode::RUSR).unwrap();
    fs::write(path.join("linked"), "not a single-link file").unwrap();
    fs::hard_link(path.join("linked"), outside.join("alias")).unwrap();
    let workspace = Workspace::open(&path).unwrap();
    assert_eq!(
        workspace
            .list("", 10)
            .unwrap()
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["src"]
    );
    fs::rename(path.join("src"), path.join("old")).unwrap();
    std::os::unix::fs::symlink(&outside, path.join("src")).unwrap();
    assert!(workspace.list("src", 10).is_err());
    assert!(workspace.list("../outside", 10).is_err());
    assert!(workspace.list(".", 10).is_err());
    assert!(workspace.list("", 0).is_err());
    assert!(workspace.list("", 1).is_err()); // budget counts even skipped entries
}

#[test]
fn protected_and_ignored_paths_cannot_be_reenabled_by_request_arguments() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("src")).unwrap();
    fs::create_dir(temp.path().join("target")).unwrap();
    fs::create_dir(temp.path().join("ignored")).unwrap();
    fs::write(temp.path().join("src/lib.rs"), "ordinary content").unwrap();
    for file in [
        ".env",
        "credentials.json",
        "test.key",
        "target/generated.rs",
        "ignored/note.txt",
    ] {
        fs::write(temp.path().join(file), "DO NOT EXPOSE").unwrap();
    }
    let tools = ReadOnly::new(
        Workspace::open(temp.path()).unwrap(),
        vec!["ignored".into()],
        vec![],
    )
    .unwrap();
    let result = call(&tools, list("", 3)).unwrap();
    assert!(result.untrusted);
    assert_eq!(result.invocation_id, "fixture:invocation-1");
    assert_eq!(
        result.data,
        Data::Files {
            paths: vec!["src/lib.rs".into()]
        }
    );
    for path in [
        ".env",
        "credentials.json",
        "test.key",
        "target/generated.rs",
        "ignored/note.txt",
        "../secret",
        "%2e%2e/secret",
    ] {
        assert_eq!(call(&tools, read(path)), Err(Error::Denied));
    }
    for args in [
        r#"{"operation":"read_file","path":".env","max_bytes":100,"read_only":true}"#,
        r#"{"operation":"read_file","path":"src/lib.rs","max_bytes":100,"root":"/"}"#,
        r#"{"operation":"read_file","path":"src/lib.rs","max_bytes":-1}"#,
        r#"{"operation":"execute_shell","command":"id"}"#,
    ] {
        assert!(serde_json::from_str::<Request>(args).is_err());
    }
}

#[test]
fn shared_builtin_path_filter_matches_reads_and_leaves_owner_narrowing_intact() {
    use demi_workspace::readonly::permits_unprotected_path;
    let temp = tempfile::tempdir().unwrap();
    let paths = [
        (".env", false),
        ("secrets.txt", false),
        ("id_rsa", false),
        ("private.key", false),
        ("ID_ED25519", false),
        ("Credentials.json", false),
        ("refs/.hidden/guide.md", false),
        ("target/guide.md", false),
        ("node_modules/guide.md", false),
        ("dist/guide.md", false),
        ("vendor/guide.md", false),
        ("refs/cert.pem", false),
        ("refs/bundle.p12", false),
        ("refs/bundle.pfx", false),
        ("refs/cache.sqlite", false),
        ("refs/state.db", false),
        ("refs/guide.md", true),
        ("ordinary.txt", true),
        ("prefix-secrets.txt", true),
    ];
    for (path, _) in paths {
        let file = temp.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "ordinary fixture content").unwrap();
    }
    let tools = ReadOnly::new(Workspace::open(temp.path()).unwrap(), vec![], vec![]).unwrap();
    for (path, allowed) in paths {
        assert_eq!(permits_unprotected_path(path), allowed, "{path}");
        assert_eq!(call(&tools, read(path)).is_ok(), allowed, "{path}");
    }
    for invalid in [
        "",
        ".",
        "../ordinary.txt",
        "/ordinary.txt",
        "refs//guide.md",
        "%2eenv",
    ] {
        assert!(!permits_unprotected_path(invalid));
    }
    let narrowed = ReadOnly::new(
        Workspace::open(temp.path()).unwrap(),
        vec!["refs".into()],
        vec!["ordinary".into()],
    )
    .unwrap();
    for path in ["refs/guide.md", "ordinary.txt"] {
        assert!(permits_unprotected_path(path));
        assert_eq!(call(&narrowed, read(path)), Err(Error::Denied));
    }
}

#[test]
fn read_and_search_only_return_sanitized_data_with_literal_query_semantics() {
    let temp = tempfile::tempdir().unwrap();
    let secret = "synthetic-secret-0123456789";
    fs::write(
        temp.path().join("code.rs"),
        format!("hello.*world\nplain {secret}\napi_key = unlisted-sensitive-value\nfinish\n"),
    )
    .unwrap();
    fs::write(
        temp.path().join("certificate.txt"),
        "-----BEGIN PRIVATE KEY-----\nmaterial\n-----END PRIVATE KEY-----",
    )
    .unwrap();
    let tools = ReadOnly::new(
        Workspace::open(temp.path()).unwrap(),
        vec![],
        vec![secret.into()],
    )
    .unwrap();
    let result = call(&tools, read("code.rs")).unwrap();
    let encoded = serde_json::to_string(&result).unwrap();
    assert!(!encoded.contains(secret));
    assert!(!encoded.contains("unlisted-sensitive-value"));
    assert!(encoded.contains("REDACTED"));
    assert_eq!(call(&tools, read("certificate.txt")), Err(Error::Denied));
    assert_eq!(
        tools.execute(secret, read("code.rs"), &AtomicBool::new(false)),
        Err(Error::InvalidArguments)
    );
    let found = call(
        &tools,
        Request::Search {
            path: "".into(),
            query: ".*".into(),
            max_depth: 0,
            max_hits: 10,
        },
    )
    .unwrap();
    let Data::Matches {
        hits,
        skipped_files,
    } = found.data
    else {
        panic!("expected matches")
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, 1);
    assert_eq!(hits[0].text, "hello.*world");
    assert_eq!(skipped_files, 1);
    let found = call(
        &tools,
        Request::Search {
            path: "".into(),
            query: secret.into(),
            max_depth: 0,
            max_hits: 10,
        },
    )
    .unwrap();
    let Data::Matches { hits, .. } = found.data else {
        panic!("expected matches")
    };
    assert!(hits.is_empty()); // no raw-secret search oracle
}

#[test]
fn budgets_and_cancellation_fail_without_partial_success() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("big.txt"), "x".repeat(20 * 1024)).unwrap();
    fs::write(temp.path().join("many.txt"), "needle\nneedle\n").unwrap();
    fs::write(temp.path().join("binary"), [255, 254, 253]).unwrap();
    let tools = ReadOnly::new(Workspace::open(temp.path()).unwrap(), vec![], vec![]).unwrap();
    assert_eq!(call(&tools, read("binary")), Err(Error::Binary));
    assert_eq!(
        call(
            &tools,
            Request::ReadFile {
                path: "big.txt".into(),
                max_bytes: 30 * 1024
            }
        ),
        Err(Error::Limit)
    );
    assert_eq!(
        call(
            &tools,
            Request::ReadFile {
                path: "big.txt".into(),
                max_bytes: usize::MAX
            }
        ),
        Err(Error::InvalidArguments)
    );
    assert_eq!(call(&tools, list("", 9)), Err(Error::InvalidArguments));
    assert_eq!(
        call(
            &tools,
            Request::Search {
                path: "".into(),
                query: "needle".into(),
                max_depth: 0,
                max_hits: 1
            }
        ),
        Err(Error::Limit)
    );
    assert_eq!(
        tools.execute("cancelled", list("", 1), &AtomicBool::new(true)),
        Err(Error::Cancelled)
    );
    for index in 0..257 {
        fs::write(temp.path().join(format!("file-{index}")), "").unwrap();
    }
    assert_eq!(call(&tools, list("", 0)), Err(Error::Limit));
}

#[test]
fn ignored_prefixes_are_component_scoped_and_traversal_depth_is_explicit() {
    let temp = tempfile::tempdir().unwrap();
    for dir in ["skip", "skipper", "src", "src/nested"] {
        fs::create_dir(temp.path().join(dir)).unwrap();
    }
    for path in ["skip/a", "skipper/b", "src/c", "src/nested/d"] {
        fs::write(temp.path().join(path), path).unwrap();
    }
    let tools = ReadOnly::new(
        Workspace::open(temp.path()).unwrap(),
        vec!["skip".into()],
        vec![],
    )
    .unwrap();
    assert_eq!(
        call(&tools, list("", 0)).unwrap().data,
        Data::Files { paths: vec![] }
    );
    assert_eq!(
        call(&tools, list("", 1)).unwrap().data,
        Data::Files {
            paths: vec!["skipper/b".into(), "src/c".into()]
        }
    );
    assert_eq!(
        call(&tools, list("src", 1)).unwrap().data,
        Data::Files {
            paths: vec!["src/c".into(), "src/nested/d".into()]
        }
    );
    assert!(
        ReadOnly::new(
            Workspace::open(temp.path()).unwrap(),
            vec!["../escape".into()],
            vec![]
        )
        .is_err()
    );
}
