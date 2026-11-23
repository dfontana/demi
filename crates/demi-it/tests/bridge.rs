//! Runs the dependency-free Pi bridge tests with Node's built-in runner.
//! The optional strict TypeScript check lives in `tests/bridge_typecheck.rs`.

mod common;
use common::World;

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

    let world = World::socket_only();
    let home = world.path("home");
    let temp = home.join("tmp");
    let config = home.join("config");
    let data = home.join("data");
    let state = home.join("state");
    let pi = home.join("pi-agent");
    for path in [&temp, &config, &data, &state, &pi] {
        std::fs::create_dir_all(path).unwrap();
    }

    let mut command = world.cmd("node");
    command
        .env("TMPDIR", &temp)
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
