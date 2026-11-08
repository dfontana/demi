//! Regression checks for the isolation and wire seams shared by every suite.
mod common;

use common::{BIN, Client, World, sql, wait_for};
use nix::sys::signal::kill;
use nix::unistd::Pid;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::time::Duration;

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
    assert_eq!(env["DEMI_PI_COMMAND"], json!([BIN, "fake-pi"]).to_string());
    for absent in [
        "DEMI_SOCKET",
        "DEMI_AGENT_ID",
        "DEMI_PARENT_ID",
        "DEMI_CACHE_DIR",
        "PI_CODING_AGENT_DIR",
        "ZMX_DIR",
        "ZMX_SESSION",
        "XDG_CACHE_HOME",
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

#[test]
fn suite_overrides_keep_fixture_lifetimes_and_command_overrides_win() {
    let mut world = World::socket_only();
    let fixture = world.path("fake zmx $(literal).py");
    fs::write(&fixture, "print('fixture alive')\n").unwrap();
    let fake = json!(["python3", fixture, "prefix with spaces", "$(literal)"]).to_string();
    world
        .extra_env
        .push(("DEMI_ZMX_COMMAND".into(), fake.clone()));
    world
        .extra_env
        .push(("DEMI_FAKE_COMPACT_DELAY_MS".into(), "3000".into()));
    assert_eq!(environment(&world)["DEMI_ZMX_COMMAND"], fake);
    let output = world.cmd("python3").arg(&fixture).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"fixture alive\n");
    let output = world
        .cmd("python3")
        .env("DEMI_FAKE_COMPACT_DELAY_MS", "500")
        .args([
            "-c",
            "import os; print(os.environ['DEMI_FAKE_COMPACT_DELAY_MS'])",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"500\n");
    assert_eq!(environment(&world)["DEMI_FAKE_COMPACT_DELAY_MS"], "3000");
    drop(world);
    assert!(!fixture.exists());
}

#[test]
fn cleanup_reaps_only_its_own_managed_daemon() {
    let mut world = World::socket_only();
    let mut other = World::socket_only();
    for sandbox in [&mut world, &mut other] {
        sandbox.daemon = Some(
            sandbox
                .cmd("python3")
                .args(["-c", "import time; time.sleep(60)"])
                .arg(sandbox.path("child-marker"))
                .spawn()
                .unwrap(),
        );
    }
    let pid = world.daemon.as_ref().unwrap().id();
    let root = world.path("");
    drop(world);
    assert!(!root.exists());
    assert!(kill(Pid::from_raw(pid as i32), None).is_err());
    assert!(other.daemon.as_mut().unwrap().try_wait().unwrap().is_none());
}

#[test]
fn rpc_retains_notifications_and_correlates_success_and_errors() {
    let world = World::socket_only();
    fs::create_dir(world.runtime()).unwrap();
    let socket = world.runtime().join("peer.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for (id, method) in [(1, "hello"), (2, "refused")] {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["id"], id);
            assert_eq!(request["method"], method);
            if id == 1 {
                assert_eq!(
                    request["params"]["protocolVersion"],
                    demi_protocol::PROTOCOL_VERSION
                );
            }
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0", "method":"notice", "params":{"sequence":id}})
            )
            .unwrap();
            let mut response = if id == 1 {
                json!({"result":{"greeted":true}})
            } else {
                json!({"error":{"code":7,"message":"expected refusal"}})
            };
            response["jsonrpc"] = json!("2.0");
            response["id"] = json!(id);
            writeln!(stream, "{response}").unwrap();
        }
    });
    let mut client = Client::connect(&socket);
    assert_eq!(
        client
            .request(
                "hello",
                json!({"client":"cli", "protocolVersion":demi_protocol::PROTOCOL_VERSION})
            )
            .unwrap(),
        json!({"greeted":true})
    );
    assert_eq!(
        client.request("refused", json!({})).unwrap_err(),
        json!({"code":7,"message":"expected refusal"})
    );
    for sequence in [1, 2] {
        let note = client.note().unwrap();
        assert_eq!(note["method"], "notice");
        assert_eq!(note["params"]["sequence"], sequence);
    }
    peer.join().unwrap();
    assert!(client.note().is_none());
}

#[test]
fn polling_checks_the_final_sample_even_at_a_zero_deadline() {
    let mut samples = 0;
    assert!(wait_for(Duration::ZERO, || {
        samples += 1;
        true
    }));
    assert_eq!(samples, 1);
    assert!(!wait_for(Duration::ZERO, || false));
}

#[test]
fn sql_queries_commit_and_use_only_the_selected_world_database() {
    let world = World::socket_only();
    let other = World::socket_only();
    for sandbox in [&world, &other] {
        fs::create_dir_all(sandbox.path("home/state/demi")).unwrap();
        assert_eq!(
            sql(sandbox, "CREATE TABLE evidence (value TEXT)"),
            json!([])
        );
    }
    assert_eq!(
        sql(&world, "INSERT INTO evidence VALUES ('committed')"),
        json!([])
    );
    assert_eq!(
        sql(&world, "SELECT value FROM evidence"),
        json!([["committed"]])
    );
    assert_eq!(sql(&other, "SELECT value FROM evidence"), json!([]));
}
