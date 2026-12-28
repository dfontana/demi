//! Focused CLI wire/output checks with an exact socket peer.
//! No harness process or fixture compatibility path is involved.
use crate::common;

use common::{BIN, World};
use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::Output;
use std::time::Duration;

#[test]
fn incompatible_daemon_is_not_reported_offline_or_a_reason_to_restart() {
    let world = World::socket_only();
    std::fs::create_dir_all(world.runtime()).unwrap();
    let listener = UnixListener::bind(world.runtime().join("demid.sock")).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let hello: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(hello["method"], "hello");
        writeln!(
            stream,
            "{}",
            json!({
                "jsonrpc":"2.0", "id":hello["id"],
                "error":{"code":demi_protocol::daemon::RpcError::VERSION,
                         "message":"protocol 9 != daemon 8; run `demi daemon restart`"}
            })
        )
        .unwrap();
    });
    let out = world.demi(&["daemon", "status"]);
    peer.join().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(
        error.contains("matching client") && error.contains("docs/guide.md"),
        "{error}"
    );
    assert!(!error.contains("not running") && !error.contains("daemon restart"));
}

#[test]
fn invalid_attach_command_payload_still_notifies_end_with_the_saved_lease() {
    let w = World::socket_only();
    let out = script(
        &w,
        &["repair", "attach", "--id", "AAA", "--force"],
        vec![
            listing(json!([row("one", "AAA", "running")])),
            (
                "attach.begin",
                json!({"id":"AAA", "force":true}),
                Ok(json!({"leaseId":"L1", "argv":17})),
            ),
            (
                "attach.end",
                json!({"id":"AAA", "leaseId":"L1"}),
                Ok(json!({
                    "leaseId":"L1", "state":"completed", "zmxSession":"demi-one-L1", "startedAt":1
                })),
            ),
        ],
        false,
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("invalid attach.begin response")
    );
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("back under Demi control")
    );
}

type Step = (&'static str, Value, Result<Value, &'static str>);

fn script(world: &World, args: &[&str], steps: Vec<Step>, identity: bool) -> Output {
    script_with_capabilities(world, args, steps, identity, &["boards.v1"])
}

fn script_with_capabilities(
    world: &World,
    args: &[&str],
    steps: Vec<Step>,
    identity: bool,
    capabilities: &[&str],
) -> Output {
    let capabilities = json!(capabilities);
    std::fs::create_dir_all(world.runtime()).unwrap();
    let socket = world.runtime().join("demid.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = || {
            let mut line = String::new();
            assert!(
                reader.read_line(&mut line).unwrap() > 0,
                "client closed early"
            );
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let hello = request();
        assert_eq!(hello["method"], "hello");
        assert_eq!(
            hello["params"],
            if identity {
                json!({"client":"cli", "protocolVersion":PROTOCOL_VERSION, "agentId":"CALLER"})
            } else {
                json!({"client":"cli", "protocolVersion":PROTOCOL_VERSION})
            }
        );
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc":"2.0", "id":hello["id"], "result":{
                "daemonVersion":"fixture", "protocolVersion":PROTOCOL_VERSION,
                "capabilities":capabilities,
                "notificationSettings":{"desktop":true,"bell":true}
            }})
        )
        .unwrap();
        for (method, params, reply) in steps {
            let call = request();
            assert_eq!(call["method"], method);
            assert_eq!(call["params"], params, "{method}");
            let mut response = json!({"jsonrpc":"2.0", "id":call["id"]});
            match reply {
                Ok(value) => response["result"] = value,
                Err(message) => response["error"] = json!({"code":1, "message":message}),
            }
            writeln!(stream, "{response}").unwrap();
        }
        // Do not close on the last expected request: a duplicate mutation
        // could otherwise be an unobserved write to a closing socket.
        let mut extra = String::new();
        assert_eq!(reader.read_line(&mut extra).unwrap(), 0, "{extra}");
    });
    let mut cmd = world.cmd(BIN);
    if identity {
        cmd.env("DEMI_SOCKET", &socket)
            .env("DEMI_AGENT_ID", "CALLER");
    } else {
        // An inherited identity from another daemon must not cross over.
        cmd.env("DEMI_SOCKET", world.path("different.sock"))
            .env("DEMI_AGENT_ID", "CALLER");
    }
    let output = cmd.args(args).output().unwrap();
    peer.join().unwrap();
    std::fs::remove_file(socket).unwrap();
    output
}

fn row(name: &str, id: &str, lifecycle: &str) -> Value {
    json!({"id":id, "name":name, "role":"worker", "depth":1, "harness":"pi",
        "cwd":"/tmp", "lifecycle":{"state":lifecycle}, "status":"idle", "openRequests":0})
}

fn listing(rows: Value) -> Step {
    ("agents.list", json!({}), Ok(rows))
}

/// The daemon's resolution of `who` (`agents.resolve`).
fn resolved(who: &str, row: Value) -> Step {
    ("agents.resolve", json!({"agent": who}), Ok(row))
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn transcript_export_does_not_mix_or_print_partial_conversations() {
    let w = World::socket_only();
    let before = json!({"launch":1,"index":2});
    let entry = json!({"at":0,"update":{"sessionUpdate":"agent_message_chunk",
        "content":{"type":"text","text":"archived sentinel"}}});
    let out = script(
        &w,
        &["data", "transcript", "root"],
        vec![
            resolved("root", row("root", "AAA", "running")),
            (
                "transcript.get",
                json!({"id":"AAA","limit":1000,"before":null}),
                Ok(json!({"entries":[entry],"before":before,"unavailableLaunches":[]})),
            ),
            (
                "transcript.get",
                json!({"id":"AAA","limit":1000,"before":before}),
                Ok(json!({"entries":[],"conversationGeneration":1,"unavailableLaunches":[]})),
            ),
        ],
        false,
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("conversation changed"),
        "{out:?}"
    );
}

#[test]
fn typed_send_and_configuration_keep_modes_identity_and_output() {
    let w = World::socket_only();
    for (flag, mode) in [
        (None, "auto"),
        (Some("--follow-up"), "follow_up"),
        (Some("--steer"), "steer"),
    ] {
        let mut args = vec!["message", "send", "worker"];
        if let Some(flag) = flag {
            args.push(flag);
        }
        args.extend(["hello", "there"]);
        let out = script(
            &w,
            &args,
            vec![
                resolved("worker", row("worker", "AAA", "running")),
                (
                    "agents.send",
                    json!({"id":"AAA", "text":"hello there", "mode":mode}),
                    Ok(json!("sent")),
                ),
            ],
            true,
        );
        assert_eq!(stdout(&out), "worker: sent\n");
    }
    let out = script(
        &w,
        &["data", "models", "worker", "fake/fake-2"],
        vec![
            resolved("worker", row("worker", "AAA", "running")),
            (
                "agents.configure",
                json!({"id":"AAA", "model":"fake/fake-2"}),
                Ok(json!({"model":"fake/fake-2", "thinking":"low"})),
            ),
        ],
        false,
    );
    assert_eq!(stdout(&out), "worker: model fake/fake-2 · thinking low\n");
}

#[test]
fn remove_binds_aliases_once_and_removes_the_joiner_before_the_creator() {
    let w = World::socket_only();
    let mut creator = row("lead", "AAA", "parked");
    let mut joiner = row("review", "BBB", "parked");
    for agent in [&mut creator, &mut joiner] {
        agent["workspaceId"] = json!("shared");
        agent["workspaceCreator"] = json!("AAA");
    }
    let out = script(
        &w,
        &["agent", "remove", "lead", "review", "AAA"],
        vec![
            resolved("lead", creator.clone()),
            resolved("review", joiner),
            resolved("AAA", creator),
            (
                "agents.remove",
                json!({"id":"BBB","workspace":"keep"}),
                Ok(json!({"workspaceForgotten":false})),
            ),
            (
                "agents.remove",
                json!({"id":"AAA","workspace":"forget"}),
                Ok(json!({"workspaceForgotten":true})),
            ),
        ],
        false,
    );
    assert_eq!(stdout(&out), "review: removed\nlead: removed\n");
}

#[test]
fn cli_writer_confirmation_requires_capability_before_any_mutation() {
    let world = World::socket_only();
    let out = script_with_capabilities(
        &world,
        &["agent", "resume", "one", "--confirm-writer-stopped"],
        vec![],
        false,
        &[],
    );
    assert!(!out.status.success() && out.stdout.is_empty());
    let reason = String::from_utf8(out.stderr).unwrap();
    assert!(reason.contains("writerReview.v1"), "{reason}");
}

#[test]
fn cli_echoes_the_exact_review_and_reports_queued_not_resumed() {
    let world = World::socket_only();
    let review = json!({"launch":1,"token":"opaque from daemon"});
    let out = script_with_capabilities(
        &world,
        &["agent", "resume", "one", "--confirm-writer-stopped"],
        vec![
            resolved("one", row("one", "AAA", "interrupted")),
            (
                "agents.resume",
                json!({"id":"AAA","repair":true,"reviewWriter":true}),
                Ok(json!({"writerReview":review})),
            ),
            (
                "agents.resume",
                json!({"id":"AAA","repair":true,"reviewWriter":true,"confirmWriterStopped":review}),
                Ok(json!({"recoveredAfterReboot":true})),
            ),
            (
                "agents.get",
                json!({"id":"AAA"}),
                Ok(json!({"row":row("one", "AAA", "queued"),"requests":[]})),
            ),
        ],
        false,
        &[demi_protocol::daemon::WRITER_REVIEW_CAPABILITY],
    );
    assert_eq!(
        stdout(&out),
        "one: queued after reboot (previous writer verified stopped)\n"
    );
}

#[test]
fn resume_all_reports_failures_like_named_resumes() {
    let w = World::socket_only();
    let rows = json!([
        row("one", "AAA", "interrupted"),
        row("two", "BBB", "interrupted")
    ]);
    // One target: its error as is, like `demi agent resume one`.
    let single = script(
        &w,
        &["agent", "resume", "--all"],
        vec![
            listing(json!([row("one", "AAA", "interrupted")])),
            ("agents.resume", json!({"id":"AAA"}), Err("refused")),
        ],
        false,
    );
    assert!(!single.status.success());
    assert_eq!(String::from_utf8(single.stderr).unwrap(), "demi: refused\n");

    // A failed refresh after a resume counts as that agent's failure; the
    // rest still run.
    let refresh = script(
        &w,
        &["agent", "resume", "--all"],
        vec![
            listing(rows.clone()),
            ("agents.resume", json!({"id":"AAA"}), Ok(json!({}))),
            ("agents.get", json!({"id":"AAA"}), Err("refresh failed")),
            ("agents.resume", json!({"id":"BBB"}), Ok(json!({}))),
            (
                "agents.get",
                json!({"id":"BBB"}),
                Ok(json!({"row":row("two", "BBB", "interrupted"), "requests":[]})),
            ),
        ],
        false,
    );
    assert!(!refresh.status.success());
    assert_eq!(
        String::from_utf8(refresh.stderr).unwrap(),
        "one: not resumed: refresh failed\ndemi: 1 of 2 agents not resumed\n"
    );
    assert_eq!(String::from_utf8(refresh.stdout).unwrap(), "two: resumed\n");
}
