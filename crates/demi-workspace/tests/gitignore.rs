#![cfg(target_os = "linux")]
use demi_workspace::{
    Workspace,
    readonly::{Data, Error, ReadOnly, Reply, Request},
};
use std::{fs, path::Path, sync::atomic::AtomicBool};

fn put(root: &Path, path: &str, content: impl AsRef<[u8]>) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}
fn tools(root: &Path) -> ReadOnly {
    ReadOnly::with_gitignore(Workspace::open(root).unwrap(), vec![], vec![]).unwrap()
}
fn call(tools: &ReadOnly, request: Request) -> Result<Reply, Error> {
    tools.execute("gitignore-test", request, &AtomicBool::new(false))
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
fn search(path: &str) -> Request {
    Request::Search {
        path: path.into(),
        query: "needle".into(),
        max_depth: 8,
        max_hits: 64,
    }
}
fn paths(tools: &ReadOnly, start: &str, depth: usize) -> Vec<String> {
    let Data::Files { paths } = call(tools, list(start, depth)).unwrap().data else {
        panic!("not files")
    };
    paths
}

#[test]
fn precedence_last_line_negation_and_case_are_component_exact() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        ".gitignore",
        "*.txt\n!keep.txt\nsub/local.txt\n/é.rs\n",
    );
    put(root, "sub/.gitignore", "!local.txt\n*.txt\n!local.txt\n");
    for file in [
        "keep.txt",
        "drop.txt",
        "sub/local.txt",
        "sub/drop.txt",
        "sub/KEEP.TXT",
        "sub/nested/drop.txt",
        "é.rs",
        "e\u{301}.rs",
    ] {
        put(root, file, "needle");
    }
    let t = tools(root);
    assert_eq!(
        paths(&t, "", 3),
        ["e\u{301}.rs", "keep.txt", "sub/KEEP.TXT", "sub/local.txt"]
    );
    assert_eq!(call(&t, read("drop.txt")), Err(Error::Denied));
    assert_eq!(call(&t, read("é.rs")), Err(Error::Denied));
    assert!(call(&t, read("e\u{301}.rs")).is_ok());
    assert!(call(&t, read("sub/local.txt")).is_ok());
    assert_eq!(call(&t, read("sub/nested/drop.txt")), Err(Error::Denied));
    assert_eq!(
        call(&t, list("sub", 2)).unwrap().data,
        Data::Files {
            paths: vec!["sub/KEEP.TXT".into(), "sub/local.txt".into()]
        }
    );
}

#[test]
fn anchored_directory_doublestar_escaped_comment_and_parent_pruning() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        ".gitignore",
        "/root.txt\nbuild/\n**/generated.log\n\\#literal\n\\!literal\n# ignored comment\n!build/revive.txt\n",
    );
    for file in [
        "root.txt",
        "other/root.txt",
        "build/revive.txt",
        "nested/build/revive.txt",
        "nested/generated.log",
        "generated.log",
        "#literal",
        "!literal",
        "visible",
    ] {
        put(root, file, "needle");
    }
    put(root, "build/.gitignore", "!revive.txt\n");
    let t = tools(root);
    assert_eq!(paths(&t, "", 4), ["other/root.txt", "visible"]);
    for path in [
        "root.txt",
        "build/revive.txt",
        "nested/build/revive.txt",
        "nested/generated.log",
        "generated.log",
        "#literal",
        "!literal",
    ] {
        assert_eq!(call(&t, read(path)), Err(Error::Denied), "{path}");
    }
    assert_eq!(call(&t, list("build", 1)), Err(Error::Denied));
    assert_eq!(call(&t, search("build")), Err(Error::Denied));
    assert!(call(&t, read("other/root.txt")).is_ok());
}

#[test]
fn pinned_matcher_dialect_handles_crlf_bom_spaces_classes_and_brace_alternation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        ".gitignore",
        "\u{feff}/root-only\r\ncache/\r\n*.{tmp,bak}\r\n[ab].log\r\nspace\\ \r\ntrail   \r\n",
    );
    for file in [
        "root-only",
        "other/root-only",
        "cache",
        "one.tmp",
        "two.bak",
        "a.log",
        "b.log",
        "c.log",
        "space ",
        "trail",
        "trail ",
    ] {
        put(root, file, "needle");
    }
    let t = tools(root);
    assert_eq!(
        paths(&t, "", 2),
        ["c.log", "cache", "other/root-only", "trail "]
    );
    // Directory-only rules must not deny a regular file with the same name.
    assert!(call(&t, read("cache")).is_ok());
    for file in ["one.tmp", "two.bak", "space ", "trail", "a.log", "b.log"] {
        assert_eq!(call(&t, read(file)), Err(Error::Denied), "{file}");
    }
}

#[test]
fn builtin_explicit_secret_and_hidden_policy_never_reenabled() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        ".gitignore",
        "!private/**\n!target/**\n!.env\n!secret-12345678.txt\n!.gitignore\n",
    );
    for file in ["private/file", "target/file", ".env", "secret-12345678.txt"] {
        put(root, file, "needle");
    }
    let t = ReadOnly::with_gitignore(
        Workspace::open(root).unwrap(),
        vec!["private".into()],
        vec!["secret-12345678".into()],
    )
    .unwrap();
    assert!(paths(&t, "", 3).is_empty());
    for path in [
        "private/file",
        "target/file",
        ".env",
        "secret-12345678.txt",
        ".gitignore",
    ] {
        assert_eq!(call(&t, read(path)), Err(Error::Denied), "{path}");
    }
    assert_eq!(call(&t, list("private", 1)), Err(Error::Denied));
}

#[test]
fn only_gitignore_under_pinned_root_is_policy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    fs::create_dir(&root).unwrap();
    put(temp.path(), ".gitignore", "code.rs\n");
    put(&root, ".ignore", "code.rs\n");
    put(&root, "code.rs", "needle");
    let t = tools(&root);
    assert_eq!(
        call(&t, read("code.rs")).unwrap().data,
        Data::Text {
            text: "needle".into()
        }
    );
    assert_eq!(paths(&t, "", 0), ["code.rs"]);
    put(&root, ".gitignore", "code.rs\n");
    assert_eq!(call(&t, read("code.rs")), Err(Error::Denied));
}

#[test]
fn policy_is_reloaded_per_execute_and_root_handle_survives_rename() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("original");
    fs::create_dir(&root).unwrap();
    put(&root, "code.rs", "needle");
    put(&root, ".gitignore", "code.rs\n");
    let t = tools(&root);
    assert_eq!(call(&t, read("code.rs")), Err(Error::Denied));
    fs::rename(&root, temp.path().join("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    put(&root, "code.rs", "replacement");
    put(&root, ".gitignore", "");
    assert_eq!(call(&t, read("code.rs")), Err(Error::Denied));
    put(&temp.path().join("moved"), ".gitignore", "");
    assert_eq!(
        call(&t, read("code.rs")).unwrap().data,
        Data::Text {
            text: "needle".into()
        }
    );
    put(&temp.path().join("moved"), ".gitignore", "code.rs\n");
    assert_eq!(call(&t, read("code.rs")), Err(Error::Denied));
    let legacy = ReadOnly::new(Workspace::open(&root).unwrap(), vec![], vec![]).unwrap();
    put(&root, ".gitignore", "[invalid\n");
    assert_eq!(
        call(&legacy, read("code.rs")).unwrap().data,
        Data::Text {
            text: "replacement".into()
        }
    );
}

#[test]
fn malformed_unreadable_and_oversized_policy_fail_without_partial_results() {
    use std::os::unix::{ffi::OsStringExt, fs::symlink};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(root, "a.txt", "needle");
    put(root, "sub/z.txt", "needle");
    let t = tools(root);
    for policy in [
        b"[bad\n".as_slice(),
        b"\xff\n",
        b"x\0y\n",
        b"#x\n".repeat(9000).as_slice(),
    ] {
        put(root, ".gitignore", policy);
        assert_eq!(call(&t, read("a.txt")), Err(Error::Limit));
        assert_eq!(call(&t, list("", 1)), Err(Error::Limit));
        assert_eq!(call(&t, search("")), Err(Error::Limit));
    }
    put(root, ".gitignore", "");
    for policy in [
        "[bad\n".as_bytes().to_vec(),
        b"#\n".repeat(1025),
        format!("#{}\n", "x".repeat(4100)).into_bytes(),
    ] {
        put(root, "sub/.gitignore", policy);
        assert_eq!(call(&t, search("")), Err(Error::Limit));
        assert_eq!(call(&t, read("sub/z.txt")), Err(Error::Limit));
    }
    fs::remove_file(root.join("sub/.gitignore")).unwrap();
    symlink("no-such-file", root.join("sub/.gitignore")).unwrap();
    assert_eq!(call(&t, search("")), Err(Error::Limit));
    fs::remove_file(root.join("sub/.gitignore")).unwrap();
    symlink(root.join("a.txt"), root.join("sub/.gitignore")).unwrap();
    assert_eq!(call(&t, search("")), Err(Error::Limit));
    fs::remove_file(root.join("sub/.gitignore")).unwrap();
    fs::hard_link(root.join("a.txt"), root.join("sub/.gitignore")).unwrap();
    assert_eq!(call(&t, search("")), Err(Error::Limit));
    fs::remove_file(root.join("sub/.gitignore")).unwrap();
    fs::create_dir(root.join("sub/.gitignore")).unwrap();
    assert_eq!(call(&t, search("")), Err(Error::Limit));
    fs::remove_dir(root.join("sub/.gitignore")).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        root.join("sub/.gitignore"),
        rustix::fs::Mode::RUSR,
    )
    .unwrap();
    assert_eq!(call(&t, search("")), Err(Error::Limit));
    fs::remove_file(root.join("sub/.gitignore")).unwrap();
    // A non-UTF8 filename is never a substitute for the exact `.gitignore` name.
    fs::write(
        root.join(std::ffi::OsString::from_vec(b".gitignore\xff".to_vec())),
        "a.txt\n",
    )
    .unwrap();
    assert!(call(&t, read("a.txt")).is_ok());
}

#[test]
fn total_bytes_probes_and_cancellation_are_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let t = tools(root);
    let mut directory = String::new();
    let policy = format!(
        "#{}\n#{}\n#{}\n#{}\n",
        "x".repeat(3800),
        "x".repeat(3800),
        "x".repeat(3800),
        "x".repeat(3800)
    );
    for _ in 0..9 {
        put(root, &format!("{directory}.gitignore"), &policy);
        directory.push_str("d/");
        fs::create_dir_all(root.join(&directory)).unwrap();
    }
    put(root, &format!("{directory}file"), "needle");
    assert_eq!(
        call(&t, read(&format!("{directory}file"))),
        Err(Error::Limit)
    );
    assert_eq!(
        t.execute("cancelled", read("file"), &AtomicBool::new(true)),
        Err(Error::Cancelled)
    );
    let other = tempfile::tempdir().unwrap();
    let mut directory = String::new();
    for _ in 0..65 {
        directory.push_str("d/");
        fs::create_dir_all(other.path().join(&directory)).unwrap();
    }
    put(other.path(), &format!("{directory}file"), "needle");
    assert_eq!(
        call(&tools(other.path()), read(&format!("{directory}file"))),
        Err(Error::Limit)
    );
}
