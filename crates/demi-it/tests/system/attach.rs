//! Attach and lease journeys against the real daemon and exact Pi RPC scripts.
//! zmx remains a test double; session files are owned by the tests.
use crate::common;
use common::{BIN, Client, World, pi_pid, sql, wait, wait_for_child_exit};
use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::{
    delivery::{AgentResult, Delivery},
    envelope::{format_requests, format_results},
    interaction::{InteractionRequest, RoutedRequest},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    time::Duration,
};

const PI_WRAPPER: &str = r#"#!/bin/sh
# Headless calls use the strict request/response peer. The other path is only
# attach-exec's foreground process; the test itself owns any session fixture.
root=${0%/*}
n=0
if [ -r "$root/launch-count" ]; then IFS= read -r n < "$root/launch-count"; fi
n=$((n + 1))
printf '%s\0' "$@" > "$root/launch-$n-argv"
if [ "${PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT+x}" ]; then
  printf 'set:%s' "$PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT" > "$root/launch-$n-snapshot"
else
  printf '<unset>' > "$root/launch-$n-snapshot"
fi
printf '%s\n' "${DEMI_CACHE_DIR-}" "${DEMI_SCRATCH_DIR-}" "${CARGO_TARGET_DIR-}" "${TMPDIR-}" > "$root/launch-$n-storage"
printf '%s\n' "$n" > "$root/launch-count"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  exec "$DEMI_TEST_BIN" scripted-pi "$@"
fi
# The interactive writer must not inherit headless or ambient zmx identity.
[ "${DEMI_HEADLESS+x}${ZMX_SESSION+x}" = "" ] || exit 90
if [ -n "${DEMI_TEST_SWITCH_SESSION:-}" ]; then
  [ -f "$DEMI_TEST_SWITCH_SESSION" ] || exit 91
  printf '%s\n' "$DEMI_TEST_SWITCH_SESSION" > "$HOME/session-switched-$DEMI_AGENT_ID"
fi
: > "$HOME/attached-$DEMI_AGENT_ID"
while [ ! -e "$HOME/finish-$DEMI_AGENT_ID" ]; do sleep 0.02; done
exit "${DEMI_TEST_TUI_EXIT:-0}"
"#;

impl World {
    fn for_attach() -> Self {
        let mut world = Self::socket_only();
        fs::write(world.path("pi-wrapper.sh"), PI_WRAPPER).unwrap();
        fs::set_permissions(
            world.path("pi-wrapper.sh"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(world.path("zmx.py"), ZMX).unwrap();
        world.extra_env.extend([
            ("DEMI_TEST_BIN".into(), BIN.into()),
            (
                "DEMI_PI_COMMAND".into(),
                json!([world.path("pi-wrapper.sh")]).to_string(),
            ),
            ("ZMX_SESSION".into(), "owner-parent-must-not-leak".into()),
            (
                "DEMI_ZMX_COMMAND".into(),
                json!(["python3", world.path("zmx.py")]).to_string(),
            ),
        ]);
        world
    }

    fn start_attach(&mut self) {
        self.start_with_mcp_snapshot(None);
    }

    fn start_with_mcp_snapshot(&mut self, snapshot: Option<&str>) {
        let env: Vec<_> = snapshot
            .map(|snapshot| ("PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT", snapshot))
            .into_iter()
            .collect();
        self.start_daemon(&env);
    }

    fn finish(&self, id: &str) {
        let path = self.path(&format!("home/finish-{id}"));
        let _ = fs::remove_file(&path);
        fs::write(path, "").unwrap();
    }

    fn launches(&self) -> Vec<Value> {
        let count = fs::read_to_string(self.path("launch-count"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0);
        (1..=count)
            .map(|n| {
                let bytes = fs::read(self.path(&format!("launch-{n}-argv"))).unwrap();
                let mut args: Vec<_> = bytes.split(|b| *b == 0).collect();
                if args.last().is_some_and(|arg| arg.is_empty()) {
                    args.pop();
                }
                let argv: Vec<String> = args
                    .into_iter()
                    .map(|part| String::from_utf8(part.to_vec()).unwrap())
                    .collect();
                let snapshot =
                    fs::read_to_string(self.path(&format!("launch-{n}-snapshot"))).unwrap();
                json!({"argv":argv,"mcpSnapshot":snapshot})
            })
            .collect()
    }

    fn wait_launches(&self, count: usize) -> Vec<Value> {
        assert!(
            wait(|| self.launches().len() >= count),
            "Pi launch log never reached {count}: {:?}",
            self.launches()
        );
        self.launches()
    }
}

impl Client {
    fn state(&mut self, id: &str) -> Value {
        self.ok("attach.status", json!({"id":id}))
    }

    fn message_text(&mut self, id: &str) -> String {
        self.ok("transcript.get", json!({"id":id})).to_string()
    }

    fn begin(&mut self, id: &str, force: bool) -> Value {
        self.ok("attach.begin", json!({"id":id,"force":force}))
    }

    fn completed(&mut self, id: &str) {
        assert!(wait(|| self.state(id)["state"] == "completed"));
        self.idle(id);
    }
}

#[test]
fn attached_pi_keeps_scoped_output_and_its_lease_blocks_prune() {
    let mut w = World::for_attach();
    let repo = w.init_repo("attach-storage", "seed", "seed", true);
    w.start_attach();
    let mut c = w.client();
    let worker = c.ok(
        "agents.spawn",
        json!({
            "role":"worker", "name":"attached-storage", "cwd":repo,
            "workspace":{"kind":"isolated", "base":"main"}
        }),
    );
    let id = worker["id"].as_str().unwrap();
    c.idle(id);
    w.wait_launches(1);
    let route = fs::read_to_string(w.path("launch-1-storage")).unwrap();
    let cache = route.lines().next().unwrap();
    assert!(Path::new(cache).join("scratch").is_dir());
    let scopes = c.ok("cache.list", json!({}));
    let scope = scopes["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == cache)
        .unwrap()["scopeId"]
        .as_str()
        .unwrap();
    c.begin(id, false);
    w.wait_launches(2);
    assert_eq!(
        fs::read_to_string(w.path("launch-2-storage")).unwrap(),
        route
    );
    assert!(
        c.request("cache.prune", json!({"scopeId":scope,"apply":true}))
            .is_err()
    );
    add_empty_hydration(&w);
    w.finish(id);
    c.completed(id);
}

fn gated_text_exchange(input: &str, output: &str, gate: &Path, before_reply: bool) -> Value {
    let mut exchange = common::pi_text_exchange(input, output);
    let index = usize::from(!before_reply);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(index, json!({"wait":gate}));
    exchange
}

fn gated_reply_tail_exchange(input: &str, reply: &str, prefix: &str, gate: &Path) -> Value {
    assert!(reply.starts_with(prefix));
    let suffix = &reply[prefix.len()..];
    assert!(!suffix.is_empty());

    let mut exchange = common::pi_text_exchange(input, reply);
    let emit = exchange["emit"].as_array_mut().unwrap();
    let update = emit
        .iter()
        .position(|output| output["record"]["assistantMessageEvent"]["type"] == "text_delta")
        .expect("assistant text update");
    emit[update]["record"]["assistantMessageEvent"]["delta"] = json!(prefix);
    emit.insert(update + 1, json!({"wait":gate}));
    emit.insert(
        update + 2,
        json!({
            "record":{
                "type":"message_update",
                "assistantMessageEvent":{"type":"text_delta","delta":suffix}
            }
        }),
    );
    exchange
}

fn follow_up_exchange(input: &str, output: &str) -> Value {
    let mut exchange = common::pi_text_exchange(input, output);
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    exchange
}

fn logged_rpc_inputs(w: &World, id: &str, launch: u32) -> Vec<Value> {
    fs::read_to_string(w.path(&format!("home/state/demi/agents/{id}/events.{launch}.log")))
        .unwrap()
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.splitn(4, '\t').collect();
            (fields.get(1) == Some(&"i"))
                .then(|| serde_json::from_str(fields.get(3).copied().unwrap_or_default()).ok())
                .flatten()
        })
        .collect()
}

fn add_empty_hydration(w: &World) {
    w.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"get_entries"},
            "emit":[{"reply":{"success":true,"data":{"entries":[],"leafId":null}}}]
        })],
    );
}

fn message_entry(id: &str, parent: Option<&str>, role: &str, text: &str) -> Value {
    json!({
        "type":"message", "id":id, "parentId":parent,
        "timestamp":"2026-01-01T00:00:00.000Z",
        "message":{"role":role,"content":[{"type":"text","text":text}],"timestamp":1760000000000_u64}
    })
}

fn write_session(w: &World, id: &str, entries: &[Value]) {
    let path = w.path(&format!("home/data/demi/pi-sessions/{id}/{id}.jsonl"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut lines = vec![json!({"type":"session","version":3,"id":"fixture-session","timestamp":"2026-01-01T00:00:00.000Z"}).to_string()];
    lines.extend(entries.iter().map(Value::to_string));
    fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn append_session(w: &World, id: &str, entries: &[Value]) {
    let path = w.path(&format!("home/data/demi/pi-sessions/{id}/{id}.jsonl"));
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    for entry in entries {
        writeln!(file, "{entry}").unwrap();
    }
}

fn hydration_case(w: &World, since: &str, entries: Vec<Value>, leaf: &str) {
    w.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"get_entries","since":since},
            "emit":[{"reply":{"success":true,"data":{"entries":entries,"leafId":leaf}}}]
        })],
    );
}

fn assistant_messages(snapshot: &Value) -> Vec<String> {
    let snapshot: demi_protocol::daemon::TranscriptResult =
        serde_json::from_value(snapshot.clone()).unwrap();
    snapshot
        .entries
        .into_iter()
        .filter_map(|entry| match entry.update {
            demi_protocol::acp::SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
                demi_protocol::acp::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn option<'a>(argv: &'a [Value], flag: &str) -> &'a str {
    argv.windows(2)
        .find(|pair| pair[0] == flag)
        .and_then(|pair| pair[1].as_str())
        .unwrap_or_else(|| panic!("missing {flag} in {argv:?}"))
}

#[test]
fn capacity_is_retained_across_attach_and_a_dormant_attach_cannot_bypass_it() {
    let mut w = World::for_attach();
    w.config("[limits]\nmax_running = 1\n");
    w.start_attach();
    let mut c = w.client();

    w.expect_prompt("parked task", "parked result");
    let parked = c.spawn(&w.path("work"), "parked task");
    c.idle(&parked);
    c.ok("agents.stop", json!({"id":parked,"mode":"park"}));

    let active_task = "active dialog";
    let native = "active-question";
    w.expect_case(
        "worker",
        vec![
            json!({
                "expect":{"type":"prompt","message":active_task,"streamingBehavior":"steer"},
                "emit":[
                    {"reply":{"success":true,"data":{"disposition":"started"}}},
                    {"record":{"type":"agent_start"}},
                    {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":active_task}]}}},
                    {"record":{"type":"extension_ui_request","id":native,"method":"select","title":"Choose","options":["one","two"]}}
                ]
            }),
            json!({"expect":{"type":"extension_ui_response","id":native,"cancelled":true}}),
            json!({
                "expect":{"type":"clear_queue"},
                "emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]
            }),
            json!({
                "expect":{"type":"abort"},
                "emit":[
                    {"record":{"type":"message_start","message":{"role":"assistant"}}},
                    {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"interrupted"}],"stopReason":"error","errorMessage":"This operation was aborted"}}},
                    {"record":{"type":"agent_end","messages":[],"willRetry":false}},
                    {"record":{"type":"agent_settled","aborted":true}},
                    {"reply":{"success":true}}
                ]
            })
        ],
    );
    let active = c.spawn(&w.path("work"), active_task);
    assert!(wait(|| c.row(&active)["status"] == "waiting_input"));
    let error = c.request("attach.begin", json!({"id":parked})).unwrap_err();
    assert_eq!(
        error["code"],
        demi_protocol::daemon::RpcError::ATTACH_NOT_ADMITTED
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("capacity limit")
    );
    assert_eq!(c.row(&parked)["lifecycle"]["state"], "parked");

    w.expect_prompt("queued task", "queued result");
    let queued = c.spawn(&w.path("work"), "queued task");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    add_empty_hydration(&w);
    let lease = c.begin(&active, true);
    assert_eq!(c.row(&active)["lifecycle"]["state"], "attached");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    w.finish(&active);
    c.completed(&active);
    assert!(wait(|| {
        let row = c.row(&queued);
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    }));
    assert!(lease["leaseId"].is_string());
    c.ok("agents.stop", json!({"id":active,"mode":"park"}));
    c.ok("agents.stop", json!({"id":queued,"mode":"park"}));
}

#[test]
fn immediate_attach_waits_for_prompt_receipt_before_closing_rpc_stdin() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    let gate = w.pi_gate("preflight");
    let task = "preflight task";
    // Attach starts at Pi's preflight boundary, before the prompt receipt has resolved.
    w.expect_case(
        "worker",
        vec![gated_text_exchange(
            task,
            "accepted answer",
            gate.path(),
            true,
        )],
    );
    add_empty_hydration(&w);
    let id = c.spawn(&w.path("work"), task);
    let preflight = gate.wait_for_peer();
    assert_eq!(c.row(&id)["attachmentWriter"], 1);
    let mut pending = w.client();
    writeln!(
        pending.w,
        "{}",
        json!({"jsonrpc":"2.0","id":91,"method":"attach.begin","params":{"id":id}})
    )
    .unwrap();
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    let row = c.row(&id);
    assert_eq!(row["lifecycle"]["state"], "running");
    assert!(row.get("attachmentWriter").is_none());
    assert_eq!(c.ok("daemon.status", json!({}))["agents"], 1);
    assert!(
        c.request("agents.send", json!({"id":id,"text":"no race"}))
            .is_err()
    );

    let inputs = logged_rpc_inputs(&w, &id, 1);
    let prompt = inputs
        .iter()
        .position(|input| input["type"] == "prompt")
        .expect("initial task reached Pi");
    assert_eq!(inputs[prompt]["message"], task);
    assert_eq!(
        inputs
            .iter()
            .filter(|input| input["type"] == "prompt")
            .count(),
        1,
        "dispatch is consumed once"
    );
    assert!(
        inputs[prompt + 1..]
            .iter()
            .all(|input| input["type"] != "get_state"),
        "no idle-state probe while the prompt receipt/preflight is pending: {inputs:?}"
    );

    preflight.release();
    assert!(wait(|| c.state(&id)["state"] == "attached"));
    w.assert_script_exit(&id, 1);
    let lease = c.begin(&id, false);
    assert_eq!(lease["leaseId"], c.state(&id)["leaseId"]);
    assert!(
        assistant_messages(&c.ok("transcript.get", json!({"id":id})))
            .contains(&"accepted answer".to_owned())
    );
    w.finish(&id);
    c.completed(&id);
    assert_eq!(
        logged_rpc_inputs(&w, &id, 1)
            .iter()
            .filter(|input| input["type"] == "prompt")
            .count(),
        1
    );
}

#[test]
fn held_attach_history_survives_handback_even_without_a_settled_result() {
    for case in ["private", "read-only", "restart"] {
        let mut w = World::for_attach();
        w.start_attach();
        let mut owner = w.client();
        let root = common::ensure_director(&mut owner);
        let mut parent = w.agent_client(&root);
        let lead = parent.id(
            "agents.spawn",
            json!({"role":"worker","cwd":w.path("work"),"name":"Atlas"}),
        );
        owner.idle(&lead);
        assert!(parent.request("transcript.get", json!({"id":lead})).is_ok());
        let take = owner.ok(
            "project.takeQuiet",
            json!({"directorId":root,"leadId":lead,
            "expectedRevision":0,"operationId":"01M9TH7A28JVDZ30P89K9R0045"}),
        );
        assert_eq!(take["disposition"]["status"], "applied");
        let entries = [
            message_entry("private-user", None, "user", "Inspect privately"),
            message_entry(
                "private-reply",
                Some("private-user"),
                "assistant",
                "Private findings",
            ),
        ];
        let gate = w.pi_gate("pause rejoin hydration");
        if case == "read-only" {
            write_session(
                &w,
                &lead,
                &[message_entry("seed", None, "user", "Shared input")],
            );
            hydration_case(&w, "seed", vec![], "seed");
        } else {
            let mut emit = vec![
                json!({"reply":{"success":true,"data":{"entries":entries,"leafId":"private-reply"}}}),
            ];
            if case == "restart" {
                emit.insert(0, json!({"wait":gate.path()}));
            }
            w.expect_case(
                "worker",
                vec![json!({"expect":{"type":"get_entries"},"emit":emit})],
            );
        }
        owner.begin(&lead, false);
        assert!(wait(|| w.path(&format!("home/attached-{lead}")).exists()));
        if case != "read-only" {
            write_session(&w, &lead, &entries);
        }
        w.finish(&lead);
        if case == "restart" {
            let _blocked = gate.wait_for_peer();
            assert_eq!(owner.state(&lead)["state"], "resuming");
            w.kill_daemon();
            w.start_attach();
            owner = w.client();
            assert_eq!(owner.state(&lead)["state"], "failed");
        } else {
            owner.completed(&lead);
            assert_eq!(
                owner.message_text(&lead).contains("Private findings"),
                case == "private"
            );
            owner.ok("agents.stop", json!({"id":lead,"mode":"park"}));
            owner.until(&lead, "parked", |r| r["lifecycle"]["state"] == "parked");
        }
        assert_eq!(
            sql(&w, "SELECT COUNT(*) FROM project_private_results"),
            json!([[0]])
        );
        let protected = case != "read-only";
        assert_eq!(
            sql(&w, "SELECT active FROM project_live_work"),
            if protected { json!([[0]]) } else { json!([]) }
        );
        let hand = owner.ok(
            "project.handbackLive",
            json!({"directorId":root,"leadId":lead,
            "expectedRevision":1,"operationId":"01M9TH7A28JVDZ30P89K9R0046"}),
        );
        assert_eq!(hand["disposition"]["status"], "applied", "{hand}");
        let check = |w: &World| {
            let result = w
                .agent_client(&root)
                .request("transcript.get", json!({"id":lead}));
            assert_eq!(result.is_err(), protected, "{case}: {result:?}");
            if case == "private" {
                assert!(w.client().message_text(&lead).contains("Private findings"));
            }
            assert_eq!(
                sql(w, "SELECT value FROM meta WHERE key='schema_version'"),
                json!([[if protected { "9" } else { "3" }]])
            );
        };
        check(&w);
        w.restart();
        check(&w);
        w.stop_daemon();
    }
}

#[test]
fn restart_midstream_after_completed_attach_keeps_hydration_and_partial_reply() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("seed", "ready");
    let id = c.spawn(&w.path("work"), "seed");
    c.idle(&id);
    write_session(
        &w,
        &id,
        &[
            message_entry("seed-user", None, "user", "seed"),
            message_entry("seed-answer", Some("seed-user"), "assistant", "ready"),
        ],
    );
    let attached = [message_entry(
        "attached-answer",
        Some("seed-answer"),
        "assistant",
        "attached reply",
    )];
    hydration_case(&w, "seed-answer", attached.to_vec(), "attached-answer");
    let _lease = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    append_session(&w, &id, &attached);
    w.finish(&id);
    c.completed(&id);
    assert_eq!(
        assistant_messages(&c.transcript(&id)),
        ["ready", "attached reply"]
    );
    let pid = pi_pid(&w, &id, 2);

    let reply = format!("BEGIN-PREFIX{}END-SUFFIX", "-middle-".repeat(50));
    let prefix = "BEGIN-PREFIX-middle--middle";
    let gate = w.pi_gate("reply-tail");
    w.expect_case(
        "worker",
        vec![gated_reply_tail_exchange(
            "stream whole reply",
            &reply,
            prefix,
            gate.path(),
        )],
    );
    c.ok("agents.send", json!({"id":id,"text":"stream whole reply"}));
    assert!(wait(|| {
        assistant_messages(&c.ok("transcript.get", json!({"id":id})))
            .concat()
            .ends_with(prefix)
    }));
    let partial = assistant_messages(&c.ok("transcript.get", json!({"id":id}))).concat();
    assert!(!partial.contains("END-SUFFIX"), "{partial}");

    w.restart();
    wait_for_child_exit(pid);
    let mut c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    let finished = c.transcript(&id);
    assert_eq!(
        assistant_messages(&finished),
        ["ready", "attached reply", prefix]
    );

    let inputs = logged_rpc_inputs(&w, &id, 2);
    assert_eq!(
        inputs
            .iter()
            .filter(|input| input["type"] == "get_entries")
            .count(),
        1
    );
    let prompts: Vec<_> = inputs
        .iter()
        .filter(|input| input["type"] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["message"], "stream whole reply");
    assert!(!w.agent_dir(&id).join("launch.3.json").exists());
    assert_eq!(w.launches().len(), 3, "restart must not launch another Pi");

    w.restart();
    let mut c = w.client();
    assert_eq!(
        c.ok("transcript.get", json!({"id":id}))["entries"],
        finished["entries"]
    );
}

#[test]
fn mcp_modes_and_tool_modifiers_survive_launch_resume_attach_and_return() {
    let mut w = World::for_attach();
    w.start_with_mcp_snapshot(Some("stale-daemon-startup-snapshot"));
    let mut c = w.client();
    add_empty_hydration(&w);

    let inherited_snapshot = r#"{"version":1,"servers":[{"name":"linear"}]}"#;
    let cases = [
        (
            "named",
            json!({"kind":"names","names":["linear","github"]}),
            json!({"PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT":"dispatch-snapshot"}),
            Some("linear,github"),
            "set:".to_owned(),
        ),
        (
            "none",
            json!({"kind":"none"}),
            json!({"PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT":"dispatch-snapshot"}),
            None,
            r#"set:{"version":1,"servers":[]}"#.to_owned(),
        ),
        (
            "inherit-snapshot",
            json!({"kind":"inherit"}),
            json!({"PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT":inherited_snapshot}),
            None,
            format!("set:{inherited_snapshot}"),
        ),
        (
            "inherit-empty",
            json!({"kind":"inherit"}),
            json!({}),
            None,
            "set:".to_owned(),
        ),
    ];

    for (index, (name, selection, env, expected_mcp, expected_snapshot)) in
        cases.into_iter().enumerate()
    {
        let task = format!("task {name}");
        w.expect_prompt(&task, &format!("result {name}"));
        let id = c.id(
            "agents.spawn",
            json!({
                "task":task,"role":"worker","cwd":w.path("work"),"name":name,
                "mcp":selection,"tools":"+codemode,-write","env":env
            }),
        );
        c.idle(&id);
        assert!(wait(|| c
            .message_text(&id)
            .contains(&format!("result {name}"))));
        let initial = index * 4;
        assert_eq!(
            w.wait_launches(initial + 1).len(),
            initial + 1,
            "initial {name}"
        );

        c.ok("agents.stop", json!({"id":id,"mode":"park"}));
        c.ok("agents.resume", json!({"id":id}));
        c.idle(&id);
        assert_eq!(
            w.wait_launches(initial + 2).len(),
            initial + 2,
            "resume {name}"
        );

        let _lease = c.begin(&id, false);
        assert_eq!(
            w.wait_launches(initial + 3).len(),
            initial + 3,
            "attach {name}"
        );
        w.finish(&id);
        c.completed(&id);
        assert_eq!(
            w.wait_launches(initial + 4).len(),
            initial + 4,
            "return {name}"
        );

        for (n, launch) in w.wait_launches(initial + 4)[initial..initial + 4]
            .iter()
            .enumerate()
        {
            let argv = launch["argv"].as_array().unwrap();
            assert!(
                argv.windows(2)
                    .any(|pair| pair == ["--tools", "+codemode,-write"])
            );
            let attached = n == 2;
            assert_eq!(
                argv.windows(2).any(|pair| pair == ["--mode", "rpc"]),
                !attached,
                "{argv:?}"
            );
            assert!(!argv.iter().any(|arg| arg == "--append-system-prompt"));
            match expected_mcp {
                Some(value) => assert!(
                    argv.windows(2).any(|pair| pair == ["--mcp", value]),
                    "{name}: expected --mcp {value:?} in {argv:?}"
                ),
                None => assert!(!argv.iter().any(|arg| arg == "--mcp"), "{name}: {argv:?}"),
            }
            assert_eq!(argv.iter().any(|arg| arg == "--no-mcp"), name == "none");
            assert_eq!(launch["mcpSnapshot"], json!(expected_snapshot), "{name}");
        }
    }
}

#[test]
fn fresh_director_hands_off_only_the_new_path_and_cannot_rotate_while_attached() {
    let mut w = World::for_attach();
    w.expect_case(
        "director",
        vec![json!({
            "expect":{"type":"get_entries"},
            "emit":[{"reply":{"success":true,"data":{"entries":[],"leafId":null}}}]
        })],
    );
    w.start_attach();
    let mut owner = w.conversation_tui();
    let id = common::ensure_director(&mut owner);
    let review = owner.fresh_review(&id);
    let old = w.wait_launches(1);
    let old_path = Path::new(option(old[0]["argv"].as_array().unwrap(), "--session"));
    let original = b"{\"type\":\"session\",\"id\":\"old\",\"version\":3}\n";
    fs::write(old_path, original).unwrap();
    assert_eq!(owner.ok("director.fresh", review)["generation"], 1);
    owner.idle(&id);
    let mut second = owner.fresh_review(&id);
    second["operationId"] = json!("01J5QG3XNBB3GFCN05XPYFC7JX");
    owner.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    assert!(owner.request("director.fresh", second).is_err());
    w.finish(&id);
    owner.completed(&id);
    let launches = w.wait_launches(4);
    let path = option(launches[1]["argv"].as_array().unwrap(), "--session");
    assert_ne!(Path::new(path), old_path);
    for launch in &launches[2..] {
        assert_eq!(
            option(launch["argv"].as_array().unwrap(), "--session"),
            path
        );
    }
    assert_eq!(fs::read(old_path).unwrap(), original);
    assert!(
        !Path::new(path).exists(),
        "Demi did not pre-create Pi history"
    );
    assert_eq!(owner.row(&id)["conversation"]["generation"], 1);
    assert!(
        owner.transcript(&id)["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn launch_model_and_thinking_survive_park_resume_and_attach() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("model seed", "ready");
    add_empty_hydration(&w);
    let id = c.id(
        "agents.spawn",
        json!({"task":"model seed","role":"worker","cwd":w.path("work"),"model":"fake/fake-2","thinking":"high"}),
    );
    c.idle(&id);
    assert!(wait(|| c.message_text(&id).contains("ready")));
    let launched = w.wait_launches(1);
    assert_eq!(
        option(launched[0]["argv"].as_array().unwrap(), "--model"),
        "fake/fake-2"
    );
    assert_eq!(
        option(launched[0]["argv"].as_array().unwrap(), "--thinking"),
        "high"
    );

    c.ok("agents.stop", json!({"id":id,"mode":"park"}));
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    let _lease = c.begin(&id, false);
    let launched = w.wait_launches(3);
    assert_eq!(
        option(launched[2]["argv"].as_array().unwrap(), "--model"),
        "fake/fake-2"
    );
    assert_eq!(
        option(launched[2]["argv"].as_array().unwrap(), "--thinking"),
        "high"
    );
    w.finish(&id);
    c.completed(&id);
    let launched = w.wait_launches(4);
    assert_eq!(
        option(launched[3]["argv"].as_array().unwrap(), "--model"),
        "fake/fake-2"
    );
    assert_eq!(
        option(launched[3]["argv"].as_array().unwrap(), "--thinking"),
        "high"
    );
}

#[test]
fn attach_is_a_fenced_single_writer_handoff_and_hydrates_without_replaying_the_task() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("seed task", "headless answer");
    let entries = vec![
        message_entry("seed-user", None, "user", "seed task"),
        message_entry(
            "seed-assistant",
            Some("seed-user"),
            "assistant",
            "headless answer",
        ),
    ];
    let attached = vec![
        message_entry(
            "attached-user",
            Some("seed-assistant"),
            "user",
            "attached user",
        ),
        message_entry(
            "attached-assistant",
            Some("attached-user"),
            "assistant",
            "attached reply",
        ),
    ];
    let id = c.spawn(&w.path("work"), "seed task");
    c.idle(&id);
    write_session(&w, &id, &entries);
    hydration_case(&w, "seed-assistant", attached.clone(), "attached-assistant");

    let pid = pi_pid(&w, &id, 1);
    let lease = c.begin(&id, false);
    wait_for_child_exit(pid);
    assert_eq!(
        fs::read_to_string(w.agent_dir(&id).join("writer.headless-1.proof")).unwrap(),
        "headless-1 reaped\n"
    );
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(w.agent_dir(&id).join("shim.lock"))
        .unwrap();
    assert!(
        matches!(
            nix::fcntl::Flock::lock(lock, nix::fcntl::FlockArg::LockExclusiveNonblock),
            Err((_, nix::errno::Errno::EWOULDBLOCK))
        ),
        "interactive session must hold the writer lock"
    );
    assert_eq!(lease["unsetEnv"], json!(["ZMX_SESSION"]));
    assert_eq!(lease["env"]["ZMX_DIR"], json!(w.path("rt/zmx")));
    assert_eq!(c.begin(&id, false)["leaseId"], lease["leaseId"]);
    for method in [
        "agents.send",
        "agents.resume",
        "agents.interrupt",
        "agents.stop",
    ] {
        let params = match method {
            "agents.stop" => json!({"id":id,"mode":"park"}),
            "agents.send" => json!({"id":id,"text":"competing"}),
            _ => json!({"id":id}),
        };
        assert!(c.request(method, params).is_err(), "{method}");
    }

    // The returned argv is the configured zmx client. It detaches like Ctrl-\\;
    // attach-exec itself keeps the writer lease until the test returns Pi.
    let args = lease["argv"].as_array().unwrap();
    let mut host = w.cmd(args[0].as_str().unwrap());
    host.args(args[1..].iter().map(|arg| arg.as_str().unwrap()))
        .env("HOME", w.path("home"));
    for (key, value) in lease["env"].as_object().unwrap() {
        host.env(key, value.as_str().unwrap());
    }
    for key in lease["unsetEnv"].as_array().unwrap() {
        host.env_remove(key.as_str().unwrap());
    }
    assert!(host.status().unwrap().success());
    append_session(&w, &id, &attached);
    assert_eq!(
        c.ok("attach.end", json!({"id":id,"leaseId":lease["leaseId"]}))["state"],
        "attached"
    );
    assert!(
        c.request("attach.end", json!({"id":id,"leaseId":"stale"}))
            .is_err()
    );

    w.finish(&id);
    c.completed(&id);
    let generation = format!("attach-{}", lease["leaseId"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(w.agent_dir(&id).join(format!("writer.{generation}.proof"))).unwrap(),
        format!("{generation} reaped\n")
    );
    assert!(wait(|| {
        let text = c.message_text(&id);
        text.contains("headless answer") && text.contains("attached reply")
    }));
    w.expect_prompt("after attach", "post-attach answer");
    c.ok("agents.send", json!({"id":id,"text":"after attach"}));
    c.idle(&id);
    assert!(c.message_text(&id).contains("post-attach answer"));

    let launch =
        fs::read_to_string(w.path(&format!("home/state/demi/agents/{id}/events.2.log"))).unwrap();
    assert_eq!(
        launch.matches("\"type\":\"prompt\"").count(),
        1,
        "only the new send, never the original task replayed"
    );
    assert!(launch.contains("after attach"));
    for launch in w.wait_launches(3) {
        let argv = launch["argv"].as_array().unwrap();
        let extension = argv.iter().position(|arg| arg == "--extension").unwrap();
        assert!(Path::new(argv[extension + 1].as_str().unwrap()).is_file());
        assert!(argv.iter().any(|arg| arg == "--session-dir"));
    }
}

#[test]
fn attached_lease_survives_daemon_restart_and_exit_while_daemon_is_down() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("restart seed", "seed answer");
    let base = vec![
        message_entry("restart-user", None, "user", "restart seed"),
        message_entry(
            "restart-assistant",
            Some("restart-user"),
            "assistant",
            "seed answer",
        ),
    ];
    let appended = vec![
        message_entry(
            "restart-attached-user",
            Some("restart-assistant"),
            "user",
            "attached user",
        ),
        message_entry(
            "restart-attached-answer",
            Some("restart-attached-user"),
            "assistant",
            "attached reply",
        ),
    ];
    let id = c.spawn(&w.path("work"), "restart seed");
    c.idle(&id);
    write_session(&w, &id, &base);
    hydration_case(
        &w,
        "restart-assistant",
        appended.clone(),
        "restart-attached-answer",
    );
    let lease = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));

    // Recreate a split from older daemons: the lease was committed but
    // the separate lifecycle write never reached SQLite.
    w.stop_daemon();
    sql(
        &w,
        &format!(r#"UPDATE agents SET lifecycle = '{{"state":"running"}}' WHERE id = '{id}'"#),
    );
    sql(&w, "CREATE TABLE repeated_attach_writes (wrote INTEGER)");
    sql(
        &w,
        &format!(
            "CREATE TRIGGER count_attach_rewrites AFTER UPDATE OF lifecycle ON agents
             WHEN NEW.id = '{id}' AND OLD.lifecycle = NEW.lifecycle
             BEGIN INSERT INTO repeated_attach_writes VALUES (1); END"
        ),
    );
    w.start_attach();
    let mut c = w.client();
    // Explicit detach-status requests exercise the live-zmx poll without
    // depending on timer ticks or comparing millisecond timestamps.
    for _ in 0..2 {
        let status = c.ok("attach.end", json!({"id":id,"leaseId":lease["leaseId"]}));
        assert_eq!(status["state"], "attached");
    }
    assert_eq!(c.begin(&id, false)["leaseId"], lease["leaseId"]);
    assert!(c.request("agents.resume", json!({"id":id})).is_err());
    assert_eq!(c.row(&id)["lifecycle"]["state"], "attached");
    assert_eq!(
        sql(&w, "SELECT COUNT(*) FROM repeated_attach_writes"),
        json!([[0]]),
        "live attached polls must not rewrite an unchanged lifecycle"
    );

    append_session(&w, &id, &appended);
    w.kill_daemon();
    w.finish(&id);
    assert!(wait(|| w.path("rt/zmx").read_dir().unwrap().all(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_none_or(|extension| extension != "json")
    })));
    w.start_attach();
    let mut c = w.client();
    c.completed(&id);
    assert!(wait(|| c.message_text(&id).contains("attached reply")));
    assert_eq!(
        w.wait_launches(3).len(),
        3,
        "one RPC, one attached writer, one resumed RPC"
    );
}

fn dialog_case(task: &str, native: &str, response: Option<&str>) -> Vec<Value> {
    let mut steps = vec![json!({
        "expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":task}]}}},
            {"record":{"type":"extension_ui_request","id":native,"method":"select","title":"Pick","options":["red","blue"]}}
        ]
    })];
    match response {
        Some(answer) => {
            steps.push(json!({
                "expect":{"type":"extension_ui_response","id":native,"value":answer},
                "emit":[
                    {"record":{"type":"message_start","message":{"role":"assistant"}}},
                    {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"answered"}}},
                    {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"answered"}]}}},
                    {"record":{"type":"agent_end","messages":[],"willRetry":false}},
                    {"record":{"type":"agent_settled","aborted":false}}
                ]
            }));
        }
        None => {
            steps.extend([
                json!({"expect":{"type":"extension_ui_response","id":native,"cancelled":true}}),
                json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
                json!({
                    "expect":{"type":"abort"},
                    "emit":[
                        {"record":{"type":"message_start","message":{"role":"assistant"}}},
                        {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"interrupted"}],"stopReason":"error","errorMessage":"This operation was aborted"}}},
                        {"record":{"type":"agent_end","messages":[],"willRetry":false}},
                        {"record":{"type":"agent_settled","aborted":true}},
                        {"reply":{"success":true}}
                    ]
                }),
            ]);
        }
    }
    steps
}

#[test]
fn default_attach_wait_keeps_pi_input_answerable_and_force_cancels_it() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    let task = "answer this question";
    w.expect_case("worker", dialog_case(task, "native-dialog", Some("blue")));
    add_empty_hydration(&w);
    let id = c.spawn(&w.path("work"), task);
    assert!(wait(|| c.row(&id)["status"] == "waiting_input"));

    let mut pending = w.client();
    let copy = id.clone();
    let join = std::thread::spawn(move || pending.begin(&copy, false));
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    assert_eq!(c.ok("daemon.status", json!({}))["agents"], 1);
    assert!(
        c.request("agents.send", json!({"id":id,"text":"no race"}))
            .is_err()
    );
    let request = c.ok("requests.list", json!({"agentId":id}))[0]["id"].clone();
    c.ok("requests.respond", json!({
        "requestId":request,
        "response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"blue"}}}
    }));
    let _lease = join.join().unwrap();
    assert!(
        c.ok("requests.list", json!({"agentId":id}))
            .as_array()
            .unwrap()
            .is_empty()
    );
    w.finish(&id);
    c.completed(&id);
    assert!(c.message_text(&id).contains("answered"));

    let task = "cancel this question";
    w.expect_case("worker", dialog_case(task, "native-force", None));
    let force_id = c.spawn(&w.path("work"), task);
    assert!(wait(|| c.row(&force_id)["status"] == "waiting_input"));
    let lease = c.begin(&force_id, true);
    assert!(lease["leaseId"].is_string());
    assert!(
        c.ok("requests.list", json!({"agentId":force_id}))
            .as_array()
            .unwrap()
            .is_empty()
    );
    w.finish(&force_id);
    c.completed(&force_id);
}

#[test]
fn interrupt_ends_a_default_attach_wait() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    let task = "interrupt while Pi awaits input";
    w.expect_case("worker", dialog_case(task, "native-interrupt", None));
    add_empty_hydration(&w);
    let id = c.spawn(&w.path("work"), task);
    assert!(wait(|| c.row(&id)["status"] == "waiting_input"));

    let mut pending = w.client();
    let copy = id.clone();
    let join = std::thread::spawn(move || pending.begin(&copy, false));
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    c.ok("agents.interrupt", json!({"id":id}));
    let lease = join.join().unwrap();
    assert_eq!(lease["leaseId"], c.state(&id)["leaseId"]);
    assert_eq!(c.state(&id)["state"], "attached");
    assert!(
        c.ok("requests.list", json!({"agentId":id}))
            .as_array()
            .unwrap()
            .is_empty()
    );
    let inputs = logged_rpc_inputs(&w, &id, 1);
    assert!(
        inputs.iter().any(|input| input["type"] == "abort"),
        "{inputs:?}"
    );
    assert!(
        inputs
            .iter()
            .any(|input| input["type"] == "extension_ui_response"),
        "the pending input request is cancelled before attach: {inputs:?}"
    );
    assert!(c.request("agents.interrupt", json!({"id":id})).is_err());

    w.finish(&id);
    c.completed(&id);
}

#[test]
fn restart_during_release_fails_without_restarting_the_handoff() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    let gate = w.pi_gate("release");
    let task = "finish before handoff";
    let mut exchange = common::pi_text_exchange(task, "complete answer");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(1, json!({"wait":gate.path()}));
    w.expect_case("worker", vec![exchange]);
    let id = c.spawn(&w.path("work"), task);
    assert!(wait(|| c.row(&id)["status"] == "thinking"));
    let pid = pi_pid(&w, &id, 1);

    let mut pending = w.client();
    writeln!(
        pending.w,
        "{}",
        json!({"jsonrpc":"2.0","id":99,"method":"attach.begin","params":{"id":id}})
    )
    .unwrap();
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    let lease = c.state(&id)["leaseId"].clone();
    w.restart();
    wait_for_child_exit(pid);
    let mut c = w.client();
    let failed = c.state(&id);
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["leaseId"], lease);
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert!(assistant_messages(&c.transcript(&id)).is_empty());
    assert!(!w.path(&format!("home/attached-{id}")).exists());
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
    assert_eq!(w.launches().len(), 1, "no RPC or zmx launch on restart");
    let inputs = logged_rpc_inputs(&w, &id, 1);
    let prompts: Vec<_> = inputs
        .iter()
        .filter(|input| input["type"] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 1, "replay never sends the task twice");
    assert_eq!(prompts[0]["message"], task);
}

#[test]
fn attach_end_reports_the_exit_and_release_ends_a_stuck_lease() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("seed", "ready");
    w.expect_prompt("back", "back response");
    add_empty_hydration(&w);
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({"DEMI_TEST_TUI_EXIT":"3"}));
    c.idle(&id);

    let first = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    let lease = json!({"id":id,"leaseId":first["leaseId"]});
    let refused = c.request("attach.release", json!({"id":id})).unwrap_err();
    assert!(matches!(refused["code"].as_i64(), Some(5 | 6)), "{refused}");
    w.finish(&id);
    assert!(wait(|| w.path("rt/zmx").read_dir().unwrap().all(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_none_or(|extension| extension != "json")
    })));
    let state = c.ok("attach.end", lease.clone())["state"].clone();
    assert!(state == "resuming" || state == "completed", "{state}");
    c.completed(&id);
    let receipt = w.path(&format!(
        "home/state/demi/agents/{id}/attach.{}.exit",
        first["leaseId"].as_str().unwrap()
    ));
    let receipt: Value = serde_json::from_str(&fs::read_to_string(receipt).unwrap()).unwrap();
    assert_eq!(receipt["code"], 3);
    assert!(c.request("attach.release", json!({"id":id})).is_err());

    for marker in ["finish", "attached"] {
        fs::remove_file(w.path(&format!("home/{marker}-{id}"))).unwrap();
    }
    let second = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    fs::write(w.path("home/zmx-list-fail"), "").unwrap();
    w.finish(&id);
    assert!(wait(|| w.path("rt/zmx").read_dir().unwrap().all(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_none_or(|extension| extension != "json")
    })));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(c.state(&id)["state"], "attached");
    assert!(
        c.request("agents.send", json!({"id":id,"text":"no"}))
            .is_err()
    );

    let listed = w.path(&format!(
        "rt/zmx/{}.json",
        second["zmxSession"].as_str().unwrap()
    ));
    fs::write(
        &listed,
        json!({"name":second["zmxSession"],"pid":0}).to_string(),
    )
    .unwrap();
    fs::remove_file(w.path("home/zmx-list-fail")).unwrap();
    let refused = c.request("attach.release", json!({"id":id})).unwrap_err();
    assert!(
        refused["message"].as_str().unwrap().contains("zmx session"),
        "{refused}"
    );
    fs::write(w.path("home/zmx-list-fail"), "").unwrap();
    fs::remove_file(listed).unwrap();
    let released = c.ok("attach.release", json!({"id":id}));
    assert_eq!(released["state"], "failed");
    assert_eq!(c.row(&id)["lifecycle"]["state"], "parked");
    fs::remove_file(w.path("home/zmx-list-fail")).unwrap();
    c.ok("agents.send", json!({"id":id,"text":"back"}));
    assert!(wait(|| c.message_text(&id).contains("back response")));
}

#[test]
fn failed_zmx_create_is_recoverable_and_a_list_probe_failure_fails_closed() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("seed", "ready");
    add_empty_hydration(&w);
    let id = c.spawn(&w.path("work"), "seed");
    c.idle(&id);

    fs::write(w.path("home/zmx-fail"), "").unwrap();
    let error = c.request("attach.begin", json!({"id":id})).unwrap_err();
    assert_eq!(error["code"], demi_protocol::daemon::RpcError::REFUSED);
    assert_eq!(c.state(&id)["state"], "failed");
    assert_eq!(c.row(&id)["lifecycle"]["state"], "parked");
    fs::remove_file(w.path("home/zmx-fail")).unwrap();

    let lease = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    fs::write(w.path("home/zmx-list-fail"), "").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(c.state(&id)["state"], "attached");
    assert!(c.request("agents.resume", json!({"id":id})).is_err());
    fs::remove_file(w.path("home/zmx-list-fail")).unwrap();
    w.finish(&id);
    c.completed(&id);
    assert_eq!(c.state(&id)["state"], "completed");
    assert!(lease["leaseId"].is_string());
}

#[test]
fn switching_pi_sessions_while_attached_does_not_replace_the_session_ref() {
    // Pi's non-RPC fixture selects this prepared alternate session while
    // attached; Demi must still reopen its own stored SessionRef on return.
    let mut w = World::for_attach();
    let switched = w.path("home/data/elsewhere/other.jsonl");
    fs::create_dir_all(switched.parent().unwrap()).unwrap();
    fs::write(
        &switched,
        format!(
            "{}\n{}\n",
            json!({"type":"session","id":"other-session","version":3}),
            message_entry(
                "other-assistant",
                None,
                "assistant",
                "another session response"
            )
        ),
    )
    .unwrap();
    w.extra_env.push((
        "DEMI_TEST_SWITCH_SESSION".into(),
        switched.to_string_lossy().into_owned(),
    ));
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("seed", "ready");
    w.expect_prompt("after switch", "original session resumed");
    let id = c.spawn(&w.path("work"), "seed");
    c.idle(&id);
    let base = vec![
        message_entry("seed-user", None, "user", "seed"),
        message_entry("seed-assistant", Some("seed-user"), "assistant", "ready"),
    ];
    write_session(&w, &id, &base);
    hydration_case(&w, "seed-assistant", Vec::new(), "seed-assistant");

    let _lease = c.begin(&id, false);
    assert!(wait(|| w
        .path(&format!("home/session-switched-{id}"))
        .is_file()));
    assert_eq!(
        fs::read_to_string(w.path(&format!("home/session-switched-{id}"))).unwrap(),
        format!("{}\n", switched.display())
    );
    w.finish(&id);
    c.completed(&id);

    let launches = w.wait_launches(3);
    assert_eq!(launches.len(), 3);
    for launch in &launches {
        let argv = launch["argv"].as_array().unwrap();
        let at = argv.iter().position(|arg| arg == "--session").unwrap();
        assert!(
            argv[at + 1]
                .as_str()
                .unwrap()
                .ends_with(&format!("{id}.jsonl"))
        );
    }
    assert!(c.state(&id)["notice"].is_null());
    let transcript = c.message_text(&id);
    assert!(
        transcript.contains("ready") && !transcript.contains("another session response"),
        "{transcript}"
    );
    c.ok("agents.send", json!({"id":id,"text":"after switch"}));
    c.idle(&id);
    assert!(c.message_text(&id).contains("original session resumed"));
}

#[test]
fn late_failed_zmx_creation_cannot_start_a_second_session_writer() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("seed", "ready");
    w.expect_prompt("RPC owns the fence", "RPC response");
    let id = c.spawn(&w.path("work"), "seed");
    c.idle(&id);
    fs::write(w.path("home/zmx-late"), "").unwrap();
    assert!(c.request("attach.begin", json!({"id":id})).is_err());
    assert_eq!(c.state(&id)["state"], "failed");

    w.restart();
    let mut c = w.client();
    c.ok("agents.send", json!({"id":id,"text":"RPC owns the fence"}));
    c.idle(&id);
    fs::write(w.path("home/start-late"), "").unwrap();
    assert!(wait(|| w.path("home/late-finished").exists()));
    assert!(!w.path(&format!("home/attached-{id}")).exists());
    assert_eq!(
        w.wait_launches(2).len(),
        2,
        "one RPC before failure, one RPC relaunch; no late TUI Pi"
    );
    assert_eq!(c.row(&id)["lifecycle"]["state"], "running");
}

fn delivery_bridge(w: &World, id: &str) -> Client {
    let mut c = Client::connect(&w.path("rt/demid.sock"));
    c.ok(
        "hello",
        json!({"client":"bridge","protocolVersion":PROTOCOL_VERSION,"agentId":id}),
    );
    c
}

fn read_claim(c: &mut Client) -> Value {
    loop {
        let value = c.note().expect("bridge claim");
        if value["method"] == "bridge.claim" {
            let claim = value["params"].clone();
            assert!(matches!(
                claim["kind"].as_str(),
                Some("deliveries" | "requests")
            ));
            assert!(!token(&claim).is_empty());
            assert!(claim["text"].is_string());
            return claim;
        }
    }
}

fn bridge_claim(c: &mut Client, kind: &str) -> Value {
    let claim = read_claim(c);
    assert_eq!(claim["kind"], kind);
    claim
}

fn token(claim: &Value) -> &str {
    claim["token"].as_str().expect("claim token")
}

fn assert_ack_refused(c: &mut Client, token: &str, message: &str) {
    let error = c
        .request("bridge.ack", json!({"token":token}))
        .expect_err("ack should be refused");
    assert_eq!(error["code"], 1);
    assert_eq!(error["message"], message);
}

fn assert_no_bridge_push(c: &mut Client) {
    c.r.get_ref()
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let mut line = String::new();
    let error =
        c.r.read_line(&mut line)
            .expect_err("unexpected bridge push or disconnect");
    assert!(
        matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        "{error}: {line}"
    );
}

const STALE_TOKEN: &str = "unknown, stale or foreign bridge claim token";
const NOT_BRIDGE: &str = "only a live bridge may acknowledge claims";

fn request_for(w: &World, worker: &str, name: &str) -> RoutedRequest {
    let row = sql(
        w,
        &format!("SELECT payload FROM requests WHERE agent_id='{worker}'"),
    );
    let request: InteractionRequest = serde_json::from_str(row[0][0].as_str().unwrap()).unwrap();
    assert_eq!(request.agent_id.0, worker);
    RoutedRequest {
        request,
        agent_name: name.into(),
    }
}

fn declare_open_question(w: &World, task: &str, id: &str, title: &str, options: &[&str]) {
    w.expect_case("worker", vec![json!({
        "expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":task}]}}},
            {"record":{"type":"extension_ui_request","id":id,"method":"select","title":title,"options":options}}
        ]
    })]);
}

#[test]
fn attached_result_without_bridge_waits_until_lease_returns() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("parent", "parent ready");
    w.expect_prompt("child task", "child result");
    add_empty_hydration(&w);
    let parent = c.spawn(&w.path("work"), "parent");
    c.idle(&parent);

    let _lease = c.begin(&parent, false);
    let mut bridge = delivery_bridge(&w, &parent);
    let child = bridge.spawn(&w.path("work"), "child task");
    drop(bridge);
    c.idle(&child);
    assert!(
        !c.message_text(&parent).contains("<agent-result"),
        "a completed child cannot write to its attached parent"
    );

    let result = format!(
        "<agent-result id=\"{child}\" name=\"w2\" turn=\"1\" status=\"done\">\nchild result\n</agent-result>"
    );
    w.expect_case(
        "worker",
        vec![follow_up_exchange(&result, "delivery accepted")],
    );
    w.finish(&parent);
    c.completed(&parent);
    assert!(wait(|| {
        let transcript = c.message_text(&parent);
        transcript.contains("<agent-result")
            && transcript.contains("child result")
            && transcript.contains("delivery accepted")
    }));
}

#[test]
fn attached_result_claim_is_reoffered_across_disconnect_and_restart_until_ack() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("parent seed", "parent ready");
    w.expect_prompt("child task", "child result");
    add_empty_hydration(&w);
    let parent = c.spawn(&w.path("work"), "parent seed");
    c.idle(&parent);
    let _lease = c.begin(&parent, false);
    let mut bridge = delivery_bridge(&w, &parent);
    let child = bridge.spawn(&w.path("work"), "child task");
    c.idle(&child);
    let first = bridge_claim(&mut bridge, "deliveries");
    let rows = sql(
        &w,
        &format!(
            "SELECT r.id,parent_id,payload FROM turn_results r JOIN result_routes route ON route.result_id=r.id WHERE worker_id='{child}'"
        ),
    );
    let row = &rows[0];
    let result: AgentResult = serde_json::from_str(row[2].as_str().unwrap()).unwrap();
    assert_eq!(result.id.0, child);
    assert_eq!(result.text, "child result");
    let expected = format_results(&[Delivery {
        id: row[0].as_str().unwrap().into(),
        worker_id: result.id,
        worker_name: result.name,
        parent_id: row[1].as_str().map(Into::into),
        turn: result.turn,
        status: result.status,
        text: result.text,
        truncated: result.truncated,
        error: result.error,
        usage: result.usage,
        owner_prompt: result.owner_prompt,
        settled_at: result.settled_at,
    }]);
    assert_eq!(
        first["text"], expected,
        "bridge and Rust render identical result bytes"
    );
    assert!(
        !c.message_text(&parent).contains("<agent-result"),
        "demid never writes an attached Pi session"
    );
    assert_ack_refused(&mut c, token(&first), NOT_BRIDGE);
    let mut foreign = delivery_bridge(&w, &parent);
    assert_ack_refused(&mut foreign, token(&first), STALE_TOKEN);
    drop(foreign);
    drop(bridge);

    let mut bridge = delivery_bridge(&w, &parent);
    let second = bridge_claim(&mut bridge, "deliveries");
    assert_eq!(second["text"], expected, "disconnect reoffers payload");
    assert_ne!(token(&second), token(&first));
    assert_ack_refused(&mut bridge, token(&first), STALE_TOKEN);
    drop(bridge);

    w.restart();
    c = w.client();
    let mut bridge = delivery_bridge(&w, &parent);
    let third = bridge_claim(&mut bridge, "deliveries");
    assert_eq!(third["text"], expected, "restart reoffers payload");
    assert_ne!(token(&third), token(&second));
    assert_ne!(token(&third), token(&first));
    assert_ack_refused(&mut bridge, token(&second), STALE_TOKEN);
    bridge.ok("bridge.ack", json!({"token":token(&third)}));
    assert_ack_refused(&mut bridge, token(&third), STALE_TOKEN);
    assert_eq!(
        c.ok("agents.wait", json!({"ids":[child],"timeoutMs":0})),
        json!({"deliveries":[],"renderedResults":""})
    );
    w.finish(&parent);
    c.completed(&parent);
    assert!(!c.message_text(&parent).contains("<agent-result"));
}

#[test]
fn attached_request_claim_reoffers_until_ack_and_dead_requests_expire_on_restart() {
    let mut w = World::for_attach();
    w.start_attach();
    let mut c = w.client();
    w.expect_prompt("parent seed", "parent ready");
    let parent = c.spawn(&w.path("work"), "parent seed");
    c.idle(&parent);
    add_empty_hydration(&w);
    let _lease = c.begin(&parent, false);
    let mut bridge = delivery_bridge(&w, &parent);
    let task = "open a question";
    declare_open_question(&w, task, "native-request", "Choose", &["red", "blue"]);
    let child = bridge.spawn(&w.path("work"), task);
    assert!(wait(|| c.row(&child)["status"] == "waiting_input"));
    let first = bridge_claim(&mut bridge, "requests");
    let expected = format_requests(&[request_for(&w, &child, "w2")]);
    assert_eq!(
        first["text"], expected,
        "bridge and Rust render identical request bytes"
    );
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );
    assert_ack_refused(&mut c, token(&first), NOT_BRIDGE);
    drop(bridge);

    let mut bridge = delivery_bridge(&w, &parent);
    let second = bridge_claim(&mut bridge, "requests");
    assert_eq!(second["text"], expected, "disconnect reoffers the request");
    assert_ne!(token(&second), token(&first));
    assert_ack_refused(&mut bridge, token(&first), STALE_TOKEN);
    drop(bridge);

    // Reoffers require an open request. A restart reaps the headless
    // requester, whereas a bridge disconnect alone leaves it waiting.
    let mut bridge = delivery_bridge(&w, &parent);
    let third = bridge_claim(&mut bridge, "requests");
    assert_eq!(
        third["text"], expected,
        "another disconnect reoffers the request"
    );
    assert_ne!(token(&third), token(&second));
    assert_ne!(token(&third), token(&first));
    assert_ack_refused(&mut bridge, token(&second), STALE_TOKEN);
    bridge.ok("bridge.ack", json!({"token":token(&third)}));
    assert_ack_refused(&mut bridge, token(&third), STALE_TOKEN);
    drop(bridge);

    // Prove acknowledgement suppresses the offer while the request is still
    // open, independently of the restart's dead-request expiry.
    let mut reconnected = delivery_bridge(&w, &parent);
    assert_ack_refused(&mut reconnected, token(&third), STALE_TOKEN);
    assert_no_bridge_push(&mut reconnected);
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );
    drop(reconnected);

    let pid = pi_pid(&w, &child, 1);
    w.restart();
    wait_for_child_exit(pid);
    c = w.client();
    assert_eq!(c.row(&child)["lifecycle"]["state"], "interrupted");
    let mut bridge = delivery_bridge(&w, &parent);
    assert_ack_refused(&mut bridge, token(&third), STALE_TOKEN);
    assert_no_bridge_push(&mut bridge);
    assert_eq!(
        c.ok("requests.list", json!({})),
        json!([]),
        "dead headless request expires"
    );
    w.finish(&parent);
    c.completed(&parent);
}

#[test]
fn partial_bridge_acceptance_keeps_other_kind_pending_for_lease_release() {
    let mut w = World::for_attach();
    w.expect_prompt("parent seed", "parent ready");
    w.expect_prompt("produce a partial result", "partial result");
    let question = "open a partial question";
    declare_open_question(&w, question, "native-partial", "Partial", &["yes", "no"]);
    add_empty_hydration(&w);
    w.start_attach();
    let mut c = w.client();
    let parent = c.spawn(&w.path("work"), "parent seed");
    c.idle(&parent);
    c.begin(&parent, false);
    let mut bridge = delivery_bridge(&w, &parent);
    let result_worker = bridge.spawn(&w.path("work"), "produce a partial result");
    let request_worker = bridge.spawn(&w.path("work"), question);
    c.idle(&result_worker);
    c.until(&request_worker, "open native question", |row| {
        row["status"] == "waiting_input"
    });

    let a = read_claim(&mut bridge);
    let b = read_claim(&mut bridge);
    assert_ne!(a["kind"], b["kind"]);
    let (delivery, request) = if a["kind"] == "deliveries" {
        (a, b)
    } else {
        (b, a)
    };
    assert_ne!(token(&delivery), token(&request));
    assert!(delivery["text"].as_str().unwrap().contains(&result_worker));
    let expected = format_requests(&[request_for(&w, &request_worker, "w3")]);
    assert_eq!(request["text"], expected);
    let request_state = || {
        sql(
        &w,
        &format!("SELECT state FROM request_routes WHERE request_id IN (SELECT id FROM requests WHERE agent_id='{request_worker}')"),
    )[0][0].clone()
    };

    bridge.ok("bridge.ack", json!({"token":token(&delivery)}));
    assert!(wait(|| sql(
        &w,
        &format!(
            "SELECT state FROM result_routes route JOIN turn_results r ON route.result_id=r.id WHERE worker_id='{result_worker}'"
        )
    )[0][0]
        == "delivered"));
    assert_eq!(
        request_state(),
        "pending",
        "accepting a delivery must not commit the independent request claim"
    );
    assert_ack_refused(&mut bridge, token(&delivery), STALE_TOKEN);
    drop(bridge);

    let mut bridge = delivery_bridge(&w, &parent);
    let reoffered = bridge_claim(&mut bridge, "requests");
    assert_eq!(reoffered["text"], expected);
    assert_ne!(token(&reoffered), token(&request));
    assert_ack_refused(&mut bridge, token(&request), STALE_TOKEN);
    assert_no_bridge_push(&mut bridge);
    drop(bridge);

    // This claim was never accepted. The lease return must send the exact
    // pending request headlessly, but not resend the committed delivery.
    w.expect_case(
        "worker",
        vec![follow_up_exchange(&expected, "pending request received")],
    );
    w.finish(&parent);
    c.completed(&parent);
    assert!(wait(|| c
        .message_text(&parent)
        .contains("pending request received")));
    assert!(!c.message_text(&parent).contains("<agent-result"));
    assert!(wait(|| request_state() == "delivered"));
    let mut stale = delivery_bridge(&w, &parent);
    assert_ack_refused(&mut stale, token(&reoffered), STALE_TOKEN);
}

const ZMX: &str = r#"
import sys,os,json,pathlib,subprocess,time
home=pathlib.Path(os.environ['HOME']); root=pathlib.Path(os.environ['ZMX_DIR']); root.mkdir(parents=True,exist_ok=True)
assert 'ZMX_SESSION' not in os.environ
if sys.argv[1]=='__late':
    while not (home/'start-late').exists(): time.sleep(.025)
    subprocess.run([sys.executable,__file__,'__watch']+sys.argv[2:])
    (home/'late-finished').touch()
elif sys.argv[1]=='__watch':
    name=sys.argv[2]; state=root/(name+'.json'); child=subprocess.Popen(sys.argv[3:])
    state.write_text(json.dumps({'name':name,'pid':os.getpid(),'child':child.pid}))
    child.wait(); state.unlink(missing_ok=True); sys.exit(child.returncode)
a=sys.argv[1:]
if a[0]=='list':
    if (home/'zmx-list-fail').exists(): sys.exit(3)
    for p in root.glob('*.json'):
        r=json.loads(p.read_text()); print('name='+r['name']+' pid='+str(r['pid'])+' clients=0')
elif a[0]=='attach' and '--labels' in a:
    if (home/'zmx-fail').exists(): print('injected create failure',file=sys.stderr); sys.exit(4)
    name=a[3]
    if (home/'zmx-late').exists():
        subprocess.Popen([sys.executable,__file__,'__late',name]+a[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
        sys.exit(4)
    subprocess.Popen([sys.executable,__file__,'__watch',name]+a[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
    for _ in range(500):
        if (root/(name+'.json')).exists(): break
        time.sleep(.01)
    else: sys.exit(5)
elif a[0]=='attach':
    # Returning from the foreground zmx client models Ctrl-\\; the watched
    # session and its writer lease remain alive.
    with open(home/'host-calls','a') as f: f.write(json.dumps({'argv':a,'cwd':os.getcwd(),'zmxDir':os.environ.get('ZMX_DIR'),'hadZmxSession':'ZMX_SESSION' in os.environ})+'\n')
else: sys.exit(2)
"#;
