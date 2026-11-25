//! Focused protocol-6 CLI wire/output checks with an exact socket peer.
//! No harness process or fixture compatibility path is involved.
mod common;

use common::{BIN, World};
use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::Output;
use std::time::Duration;

#[test]
fn invalid_attach_command_payload_still_notifies_end_with_the_saved_lease() {
    let w = World::socket_only();
    let out = script(
        &w,
        &["attach", "--force", "one"],
        vec![
            resolved("one", row("one", "AAA", "running")),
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
                "capabilities":["boards.v1","review.v1"],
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
fn typed_send_and_configuration_keep_modes_identity_and_output() {
    let w = World::socket_only();
    for (flag, mode) in [
        (None, "auto"),
        (Some("--follow-up"), "follow_up"),
        (Some("--steer"), "steer"),
    ] {
        let mut args = vec!["send", "worker"];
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
    for (command, field, value, expected) in [
        (
            "model",
            "model",
            "fake/fake-2",
            "worker: model fake/fake-2 · thinking low\n",
        ),
        (
            "thinking",
            "thinking",
            "low",
            "worker: thinking low · model fake/fake-2\n",
        ),
    ] {
        let mut params = json!({"id":"AAA"});
        params[field] = json!(value);
        let out = script(
            &w,
            &[command, "worker", value],
            vec![
                resolved("worker", row("worker", "AAA", "running")),
                (
                    "agents.configure",
                    params,
                    Ok(json!({"model":"fake/fake-2", "thinking":"low"})),
                ),
            ],
            false,
        );
        assert_eq!(stdout(&out), expected);
    }
}

#[test]
fn resume_all_reports_failures_like_named_resumes() {
    let w = World::socket_only();
    let rows = json!([
        row("one", "AAA", "interrupted"),
        row("two", "BBB", "interrupted")
    ]);
    // One target: its error as is, like `demi resume one`.
    let single = script(
        &w,
        &["resume", "--all"],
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
        &["resume", "--all"],
        vec![
            listing(rows.clone()),
            ("agents.resume", json!({"id":"AAA"}), Ok(json!({}))),
            (
                "agents.resolve",
                json!({"agent":"AAA"}),
                Err("refresh failed"),
            ),
            ("agents.resume", json!({"id":"BBB"}), Ok(json!({}))),
            resolved("BBB", row("two", "BBB", "interrupted")),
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
