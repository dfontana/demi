#![cfg(target_os = "linux")]

use demi_workspace::{MAX_READ_BYTES, TargetState, Workspace};
use std::{fs, os::unix::net::UnixListener, path::Path};
use tempfile::tempdir;

fn put(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
}

#[test]
fn rejects_ambiguous_platform_and_encoded_paths_without_leaks() {
    let temp = tempdir().unwrap();
    let root = Workspace::open(temp.path()).unwrap();
    for bad in [
        "",
        ".",
        "..",
        "../secret",
        "a/../secret",
        "a/./b",
        "a//b",
        "a/",
        "/abs",
        "//host/share",
        r"\host\share",
        r"C:\secret",
        r"a\b",
        "a:b",
        "a%2fb",
        "%2e%2e/secret",
        "a%00b",
        "a\0b",
        "a\nb",
    ] {
        assert!(root.prepare(bad).is_err(), "unexpectedly allowed {bad:?}");
        assert_eq!(
            root.read(bad, 100).unwrap_err().to_string(),
            "workspace access denied or unavailable"
        );
    }
    assert!(root.prepare(&"x".repeat(256)).is_err());
    assert!(root.prepare(&"x/".repeat(2050)).is_err());
}

#[test]
fn roots_with_shared_prefix_are_not_confused() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("work");
    let other = temp.path().join("workspace");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&other).unwrap();
    put(&other.join("secret"), "OUTSIDE");
    let gate = Workspace::open(&root).unwrap();
    let other_gate = Workspace::open(&other).unwrap();
    put(&root.join("shared"), "SAFE");
    put(&other.join("shared"), "OTHER");
    let (prepared, _) = gate.prepare("shared").unwrap();
    assert!(other_gate.read_prepared(&prepared, 100).is_err());
    assert_eq!(gate.read_prepared(&prepared, 100).unwrap(), b"SAFE");
    assert!(gate.read("../workspace/secret", 100).is_err());
    assert!(gate.read("workspace/secret", 100).is_err());
}

#[test]
fn symlink_chains_dangling_and_replaced_leaf_denied() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("root");
    let outside = temp.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    put(&root.join("ok"), "SAFE");
    put(&outside.join("secret"), "OUTSIDE");
    let gate = Workspace::open(&root).unwrap();
    std::os::unix::fs::symlink("ok", root.join("internal")).unwrap();
    std::os::unix::fs::symlink("internal", root.join("chain")).unwrap();
    std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("external")).unwrap();
    for name in ["internal", "chain", "dangling", "external/secret"] {
        assert!(gate.prepare(name).is_err());
        assert!(gate.read(name, 100).is_err());
    }
    let (prepared, state) = gate.prepare("new").unwrap();
    assert_eq!(state, TargetState::Missing);
    std::os::unix::fs::symlink(outside.join("secret"), root.join("new")).unwrap();
    assert!(gate.read_prepared(&prepared, 100).is_err());
    assert!(gate.inspect("new").is_err());
}

#[test]
fn parent_swap_and_relocation_revalidate_at_use() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("root");
    let outside = temp.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    put(&root.join("sub/file"), "SAFE");
    put(&outside.join("file"), "OUTSIDE");
    let gate = Workspace::open(&root).unwrap();
    let (prepared, state) = gate.prepare("sub/file").unwrap();
    assert_eq!(state, TargetState::Regular { size: 4 });
    let (absent, state) = gate.prepare("sub/absent").unwrap();
    assert_eq!(state, TargetState::Missing);
    fs::rename(root.join("sub"), outside.join("moved")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
    assert!(gate.read_prepared(&prepared, 100).is_err());
    assert!(gate.inspect("sub/absent").is_err());
    assert!(gate.read_prepared(&absent, 100).is_err());
    fs::remove_file(root.join("sub")).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    put(&root.join("sub/file"), "NEW");
    assert_eq!(gate.read_prepared(&prepared, 100).unwrap(), b"NEW");
    put(&root.join("sub/absent"), "NOW EXISTS");
    assert_eq!(gate.read_prepared(&absent, 100).unwrap(), b"NOW EXISTS");
}

#[test]
fn original_root_handle_survives_rename_and_path_replacement() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    put(&root.join("file"), "SAFE");
    let gate = Workspace::open(&root).unwrap();
    fs::rename(&root, temp.path().join("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    put(&root.join("file"), "REPLACEMENT");
    assert_eq!(gate.read("file", 100).unwrap(), b"SAFE");
    assert!(Workspace::open(&temp.path().join("moved/file")).is_err());
    fs::remove_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(temp.path().join("moved"), &root).unwrap();
    assert!(Workspace::open(&root).is_err());
}

#[test]
fn byte_exact_unicode_case_and_missing_parent() {
    let temp = tempdir().unwrap();
    let gate = Workspace::open(temp.path()).unwrap();
    put(&temp.path().join("Case"), "upper");
    put(&temp.path().join("é"), "composed");
    assert_eq!(gate.read("Case", 100).unwrap(), b"upper");
    assert_eq!(gate.inspect("case").unwrap(), TargetState::Missing);
    assert_eq!(gate.inspect("e\u{301}").unwrap(), TargetState::Missing);
    assert_eq!(gate.read("é", 100).unwrap(), b"composed");
    assert!(gate.inspect("missing/leaf").is_err());
}

#[test]
fn denies_special_files_hardlinks_and_bounded_growth() {
    let temp = tempdir().unwrap();
    let gate = Workspace::open(temp.path()).unwrap();
    fs::create_dir(temp.path().join("dir")).unwrap();
    let _socket = UnixListener::bind(temp.path().join("socket")).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        temp.path().join("fifo"),
        rustix::fs::Mode::RUSR,
    )
    .unwrap();
    put(&temp.path().join("original"), "LINKED");
    fs::hard_link(temp.path().join("original"), temp.path().join("alias")).unwrap();
    for name in ["dir", "socket", "fifo", "alias", "original"] {
        assert!(gate.inspect(name).is_err(), "{name}");
        assert!(gate.read(name, 100).is_err(), "{name}");
    }
    put(&temp.path().join("file"), "1234");
    assert!(gate.read("file", 3).is_err());
    assert!(gate.read("file", MAX_READ_BYTES + 1).is_err());
    assert_eq!(gate.read("file", 4).unwrap(), b"1234");
}
