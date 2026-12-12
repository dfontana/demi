//! Offline JavaScript unit tests. The annotation suite exercises controller logic;
//! DOM mocks aren't evidence about a real browser's sandbox, layout or gestures.

use crate::common;
use common::World;

#[test]
fn bridge_node_tests() {
    run("bridge/test", ".test.ts");
}

#[test]
fn annotation_controller_tests() {
    run("crates/demi-daemon/src/artifacts/ui", ".test.cjs");
}

fn run(dir: &str, suffix: &str) {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tests_dir = root.join(dir);
    let mut tests: Vec<_> = std::fs::read_dir(&tests_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", tests_dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(suffix)
        })
        .collect();
    tests.sort();
    assert!(
        !tests.is_empty(),
        "no Node tests in {}",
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
        .expect("Node 22.19+ is required for the built-in test runner");
    assert!(
        output.status.success(),
        "{dir} Node tests failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
