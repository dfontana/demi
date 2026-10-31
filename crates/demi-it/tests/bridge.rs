//! Runs the dependency-free Pi bridge tests with Node's built-in runner.

use std::process::Command;

#[test]
fn bridge_node_tests() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tests_dir = root.join("bridge/test");
    let mut tests: Vec<_> = std::fs::read_dir(&tests_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", tests_dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "ts"))
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".test.ts")
        })
        .collect();
    tests.sort();
    assert!(
        !tests.is_empty(),
        "no bridge Node tests in {}",
        tests_dir.display()
    );

    let home = tempfile::tempdir().expect("temporary HOME for Node tests");
    let temp = home.path().join("tmp");
    let config = home.path().join("config");
    let data = home.path().join("data");
    let state = home.path().join("state");
    let pi = home.path().join("pi-agent");
    for path in [&temp, &config, &data, &state, &pi] {
        std::fs::create_dir_all(path).unwrap();
    }

    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut command = Command::new("node");
    command
        .env_clear()
        .env("PATH", path)
        .env("HOME", home.path())
        .env("TMPDIR", &temp)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_STATE_HOME", &state)
        .env("PI_CODING_AGENT_DIR", &pi)
        .args(["--test", "--experimental-strip-types"])
        .args(&tests)
        .current_dir(&root);
    let output = command
        .output()
        .expect("Node 22.19+ is required for the bridge built-in test runner");
    assert!(
        output.status.success(),
        "bridge Node tests failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
