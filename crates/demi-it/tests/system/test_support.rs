//! The sandbox every integration suite runs in never reaches the owner's real state.
use crate::common;

use common::{BIN, World};
use serde_json::{Value, json};

fn environment(world: &World) -> Value {
    let output = world
        .cmd("python3")
        .args(["-c", "import json,os; print(json.dumps(dict(os.environ)))"])
        .output()
        .unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn defaults_isolate_every_command_and_fail_closed_without_real_zmx() {
    let world = World::socket_only();
    let other = World::socket_only();
    let env = environment(&world);
    assert_ne!(world.path(""), other.path(""));
    assert_eq!(env["HOME"], json!(world.path("home")));
    assert_eq!(env["XDG_STATE_HOME"], json!(world.path("home/state")));
    assert_eq!(env["XDG_DATA_HOME"], json!(world.path("home/data")));
    assert_eq!(env["XDG_CONFIG_HOME"], json!(world.path("home/config")));
    assert_eq!(env["DEMI_RUNTIME_DIR"], json!(world.runtime()));
    assert_eq!(env["JJ_CONFIG"], json!(world.path("jj.toml")));
    assert_eq!(env["GIT_CONFIG_GLOBAL"], "/dev/null");
    assert_eq!(env["GIT_CONFIG_NOSYSTEM"], "1");
    assert_eq!(
        env["DEMI_PI_COMMAND"],
        json!([BIN, "scripted-pi"]).to_string()
    );
    assert_eq!(env["DEMI_TEST_SCRIPTS"], json!(world.path("")));
    assert!(world.path("worker.json").is_file());
    assert!(world.path("director.json").is_file());
    for absent in [
        "DEMI_SOCKET",
        "DEMI_AGENT_ID",
        "DEMI_PARENT_ID",
        "DEMI_CACHE_DIR",
        "PI_CODING_AGENT_DIR",
        "ZMX_DIR",
        "ZMX_SESSION",
        "XDG_CACHE_HOME",
        "DEMI_TEST_SCRIPT",
    ] {
        assert!(env.get(absent).is_none(), "inherited {absent}");
    }
    let guard: Vec<String> =
        serde_json::from_str(env["DEMI_ZMX_COMMAND"].as_str().unwrap()).unwrap();
    assert_eq!(guard, [world.path("no-zmx").to_str().unwrap()]);
    let failure = world
        .cmd(&guard[0])
        .current_dir(other.path("work"))
        .status()
        .unwrap_err();
    assert_eq!(failure.kind(), std::io::ErrorKind::NotFound);
    // A reused command template can be applied to any executable, not just demi.
    let command = world.cmd("python3");
    assert_eq!(
        command.get_current_dir(),
        Some(world.path("work").as_path())
    );
}
