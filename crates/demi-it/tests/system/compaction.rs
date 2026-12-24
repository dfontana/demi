//! Owner Send against the real daemon and a privately gated Pi peer.
use std::fs;
use std::thread;

use serde_json::{Value, json};

use crate::common;
use common::{Client, World, pi_telemetry, pi_text_exchange, sql, wait};

fn scripted(world: &World, steps: Vec<Value>) {
    world.scripted_role("worker", json!({"reusable":pi_telemetry(), "steps":steps}));
}

fn worker(world: &World) -> String {
    let mut c = world.client();
    let id = c.id(
        "agents.spawn",
        json!({"cwd":world.path("work"), "role":"worker", "name":"w"}),
    );
    c.idle(&id);
    id
}

fn compact(world: &World, id: &str) -> thread::JoinHandle<Result<Value, Value>> {
    let (mut c, id) = (world.client(), id.to_owned());
    thread::spawn(move || c.request("agents.compact", json!({"id":id})))
}

fn send(c: &mut Client, id: &str, text: &str, mode: &str) -> Value {
    c.ok("agents.send", json!({"id":id,"text":text,"mode":mode}))
}

fn journal(world: &World, id: &str, launch: u32) -> Vec<Value> {
    fs::read_to_string(world.agent_dir(id).join(format!("events.{launch}.log")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut field = line.splitn(4, '\t');
            (field.nth(1)? == "i").then_some(())?;
            serde_json::from_str(field.nth(1)?).ok()
        })
        .collect()
}

fn prompts(world: &World, id: &str, launch: u32) -> Vec<Value> {
    journal(world, id, launch)
        .into_iter()
        .filter(|r| r["type"] == "prompt")
        .collect()
}

fn check_prompt(r: &Value, text: &str, streaming: &str) {
    assert_eq!(r["message"], text);
    assert_eq!(r["streamingBehavior"], streaming);
    assert_eq!(r["_meta"]["demi"]["origin"], "human");
}

fn compact_start(reason: &str) -> Value {
    json!({"record":{"type":"compaction_start","reason":reason}})
}

fn compact_end(reason: &str, will_retry: bool) -> Value {
    json!({"record":{"type":"compaction_end","reason":reason,"result":{"summary":"new summary"},"willRetry":will_retry}})
}

#[test]
fn fresh_does_not_overtake_a_manual_compaction_or_its_accepted_input() {
    let mut world = World::sandbox();
    let gate = world.pi_gate("director compact receipt");
    world.expect_case(
        "director",
        vec![json!({"expect":{"type":"compact"},"emit":[
            compact_start("manual"),compact_end("manual",false),{"wait":gate.path()},
            {"reply":{"success":true,"data":{"tokensBefore":12}}}
        ]})],
    );
    world.expect_case("director", vec![pi_text_exchange("keep me", "still here")]);
    world.start_daemon(&[]);
    let mut owner = world.conversation_tui();
    let id = common::ensure_director(&mut owner);
    let review = owner.fresh_review(&id);
    let receipt = compact(&world, &id);
    let release = gate.wait_for_peer();
    assert!(wait(|| owner
        .transcript(&id)
        .to_string()
        .contains("new summary")));
    assert_eq!(send(&mut owner, &id, "keep me", "steer"), "queued");
    assert!(owner.request("director.fresh", review.clone()).is_err());
    assert!(prompts(&world, &id, 1).is_empty());
    release.release();
    receipt.join().unwrap().unwrap();
    assert!(wait(|| owner
        .transcript(&id)
        .to_string()
        .contains("still here")));
    owner.idle(&id);
    assert_eq!(prompts(&world, &id, 1).len(), 1);
    assert!(
        owner.request("director.fresh", review).is_err(),
        "new turn invalidates confirmation"
    );
    assert_eq!(owner.row(&id)["conversation"]["generation"], 0);
}

#[test]
fn agent_probes_during_compaction_neither_replay_a_send_nor_stop_the_writer() {
    use demi_protocol::daemon::RpcError;

    let mut world = World::sandbox();
    let gate = world.pi_gate("compact before receipt");
    scripted(
        &world,
        vec![json!({"expect":{"type":"compact"},"emit":[
            compact_start("manual"),compact_end("manual",false),{"wait":gate.path()},
            {"reply":{"success":true,"data":{"tokensBefore":12}}}
        ]})],
    );
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = common::ensure_director(&mut owner);
    let mut lead = world.agent_client(&director);
    let id = lead.id(
        "agents.spawn",
        json!({"cwd":world.path("work"), "role":"worker", "name":"w"}),
    );
    owner.idle(&id);
    let compact = compact(&world, &id);
    let release = gate.wait_for_peer();
    // An idle-looking row and compaction_end are not the compact receipt.
    assert!(wait(|| owner
        .transcript(&id)
        .to_string()
        .contains("new summary")));
    let refusal = lead
        .request("agents.send", json!({"id":id,"text":"do not replay"}))
        .unwrap_err();
    assert_eq!(refusal["code"], RpcError::SEND_BLOCKED_BY_COMPACTION);
    assert_eq!(refusal["noEffect"], "refused");
    assert_eq!(
        lead.ok("agents.sendReady", json!({"id":id,"timeoutMs":100})),
        "timed_out"
    );
    release.release();
    compact.join().unwrap().unwrap();
    assert_eq!(
        lead.ok("agents.sendReady", json!({"id":id,"timeoutMs":1000})),
        "ready"
    );
    let plan = lead.ok("agents.cleanupPlan", json!({"id":id}));
    assert_eq!(plan["agentId"], id);
    assert_eq!(plan["next"], "settleWriter");
    assert!(prompts(&world, &id, 1).is_empty());
    assert_eq!(owner.row(&id)["lifecycle"]["state"], "running");
    lead.ok("agents.stop", json!({"id":id,"mode":"park"}));
    owner.until(&id, "parked writer", |r| {
        r["lifecycle"]["state"] == "parked"
    });
    assert_eq!(
        lead.ok("agents.sendReady", json!({"id":id,"timeoutMs":1000})),
        "unavailable"
    );
    assert_eq!(
        lead.ok("agents.cleanupPlan", json!({"id":id}))["next"],
        "removeKeep"
    );
    assert_eq!(owner.row(&id)["lifecycle"]["state"], "parked");
    assert!(prompts(&world, &id, 1).is_empty());
    world.assert_script_exit(&id, 1);
    assert!(!world.agent_dir(&id).join("events.2.log").exists());
}

#[test]
fn manual_compaction_queues_before_start_and_after_end_in_fifo_order() {
    let mut world = World::sandbox();
    let before = world.pi_gate("before manual start");
    let after = world.pi_gate("after manual end before receipt");
    let mut follow_up = pi_text_exchange("second\nline", "second answer");
    follow_up["expect"]["streamingBehavior"] = json!("followUp");
    scripted(
        &world,
        vec![
            json!({"expect":{"type":"compact"},"emit":[
                {"wait":before.path()}, compact_start("manual"), compact_end("manual",false),
                {"wait":after.path()}, {"reply":{"success":true,"data":{"tokensBefore":12}}}
            ]}),
            pi_text_exchange("  first  ", "first answer"),
            follow_up,
        ],
    );
    world.start_daemon(&[]);
    let id = worker(&world);
    let mut owner = world.client();
    let compact = compact(&world, &id);
    let release_before = before.wait_for_peer();
    assert_eq!(owner.row(&id)["status"], "idle");
    assert_eq!(send(&mut owner, &id, "  first  ", "steer"), "queued");
    assert!(owner.request("agents.compact", json!({"id":id})).is_err());
    assert!(
        owner
            .request("agents.send", json!({"id":id,"text":"/extension"}))
            .is_err()
    );
    assert!(prompts(&world, &id, 1).is_empty());
    release_before.release();
    let release_after = after.wait_for_peer();
    assert!(wait(|| {
        owner.row(&id)["status"] == "idle"
            && owner.transcript(&id).to_string().contains("new summary")
    }));
    assert_eq!(send(&mut owner, &id, "second\nline", "follow_up"), "queued");
    let row = owner.row(&id);
    assert!(row.get("held").is_none());
    assert_eq!(row["queued"].as_array().unwrap().len(), 2);
    assert!(owner.request("agents.compact", json!({"id":id})).is_err());
    owner.ok("agents.commands", json!({"id":id}));
    assert!(prompts(&world, &id, 1).is_empty());
    release_after.release();
    assert_eq!(compact.join().unwrap().unwrap()["tokensBefore"], 12);
    assert!(wait(|| owner
        .transcript(&id)
        .to_string()
        .contains("second answer")));
    let records = prompts(&world, &id, 1);
    assert_eq!(records.len(), 2);
    check_prompt(&records[0], "  first  ", "steer");
    check_prompt(&records[1], "second\nline", "followUp");
    assert!(owner.row(&id).get("held").is_none());
    world.check_script_exit("w");
}

#[test]
fn automatic_compaction_requires_original_prompt_receipt_and_outer_settlement() {
    for reason in ["threshold", "overflow"] {
        let mut world = World::sandbox();
        let boundary = world.pi_gate("automatic compaction open");
        let settle = world.pi_gate("after automatic compaction end");
        let started = json!({"reply":{"success":true,"data":{"disposition":"started"}}});
        let agent_start = json!({"record":{"type":"agent_start"}});
        let mut original = Vec::new();
        if reason == "overflow" {
            original.extend([
                started.clone(),
                agent_start.clone(),
                json!({"record":{"type":"agent_end"}}),
            ]);
        }
        original.extend([
            compact_start(reason),
            json!({"wait":boundary.path()}),
            compact_end(reason, reason == "overflow"),
            json!({"wait":settle.path()}),
        ]);
        if reason == "threshold" {
            original.extend([started, agent_start]);
        }
        original.push(json!({"record":{"type":"agent_settled","aborted":false}}));
        scripted(
            &world,
            vec![
                json!({"expect":{"type":"prompt","message":"original","streamingBehavior":"steer"},"emit":original}),
                pi_text_exchange("send during auto compaction", "after outer settlement"),
            ],
        );
        world.start_daemon(&[]);
        let id = worker(&world);
        let mut owner = world.client();
        let (mut c, original_id) = (world.client(), id.clone());
        let original = thread::spawn(move || send(&mut c, &original_id, "original", "auto"));
        let release_boundary = boundary.wait_for_peer();
        owner.until(&id, "compacting", |r| r["status"] == "compacting");
        assert_eq!(
            send(&mut owner, &id, "send during auto compaction", "steer"),
            "queued"
        );
        assert_eq!(prompts(&world, &id, 1).len(), 1);
        release_boundary.release();
        let release_settle = settle.wait_for_peer();
        owner.until(&id, "compaction ended", |r| {
            r["status"]
                == if reason == "threshold" {
                    "idle"
                } else {
                    "thinking"
                }
        });
        owner.ok("agents.commands", json!({"id":id}));
        assert_eq!(
            prompts(&world, &id, 1).len(),
            1,
            "premature native prompt: {reason}"
        );
        release_settle.release();
        assert_eq!(original.join().unwrap(), "sent");
        assert!(wait(|| owner
            .transcript(&id)
            .to_string()
            .contains("after outer settlement")));
        let records = prompts(&world, &id, 1);
        assert_eq!(records.len(), 2);
        check_prompt(&records[1], "send during auto compaction", "steer");
        world.check_script_exit("w");
    }
}

#[test]
fn dequeue_takes_back_owner_compaction_input_without_cancelling_compaction() {
    let mut world = World::sandbox();
    let gate = world.pi_gate("before manual end");
    scripted(
        &world,
        vec![
            json!({"expect":{"type":"compact"},"emit":[compact_start("manual"),{"wait":gate.path()},compact_end("manual",false),{"reply":{"success":true,"data":{}}}]}),
        ],
    );
    world.start_daemon(&[]);
    let id = worker(&world);
    let mut owner = world.client();
    // Simulate the distinct durable prefix left by a prior capacity stop.
    sql(
        &world,
        &format!(
            "INSERT INTO held_prompts VALUES ('{id}', '[{{\"text\":\"older held\",\"mode\":\"auto\",\"origin\":\"human\"}}]')"
        ),
    );
    let compact = compact(&world, &id);
    let release = gate.wait_for_peer();
    assert_eq!(send(&mut owner, &id, "take me back", "auto"), "queued");
    assert_eq!(
        send(&mut owner, &id, "take me back too", "follow_up"),
        "queued"
    );
    assert_eq!(
        owner.ok("agents.dequeue", json!({"id":id}))["cleared"],
        json!(["take me back", "take me back too"])
    );
    assert_eq!(owner.row(&id)["held"], 1);
    assert_eq!(owner.row(&id)["status"], "compacting");
    release.release();
    compact.join().unwrap().unwrap();
    assert!(prompts(&world, &id, 1).is_empty());
    world.check_script_exit("w");
}

#[test]
fn park_holds_queued_text_until_explicit_resume() {
    let mut world = World::sandbox();
    let gate = world.pi_gate("before compact cancellation");
    let abort = world.pi_gate("park has issued abort");
    scripted(
        &world,
        vec![
            json!({"expect":{"type":"compact"},"emit":[compact_start("manual"),{"wait":gate.path()},
                {"record":{"type":"compaction_end","reason":"manual","aborted":true}},
                {"reply":{"success":false,"error":"compaction cancelled"}}
            ]}),
            json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
            json!({"expect":{"type":"abort"},"emit":[{"wait":abort.path()},{"reply":{"success":true}}]}),
        ],
    );
    world.start_daemon(&[]);
    let id = worker(&world);
    let mut owner = world.client();
    let compact = compact(&world, &id);
    let release = gate.wait_for_peer();
    assert_eq!(send(&mut owner, &id, "keep for resume", "auto"), "queued");
    let (mut parker, parked_id) = (world.client(), id.clone());
    let park =
        thread::spawn(move || parker.ok("agents.stop", json!({"id":parked_id,"mode":"park"})));
    abort.release();
    assert!(prompts(&world, &id, 1).is_empty());
    release.release();
    assert!(compact.join().unwrap().is_err());
    park.join().unwrap();
    assert_eq!(owner.row(&id)["lifecycle"]["state"], "parked");
    assert_eq!(owner.row(&id)["held"], 1);
    assert!(prompts(&world, &id, 1).is_empty());
    scripted(
        &world,
        vec![pi_text_exchange("keep for resume", "resumed reply")],
    );
    owner.ok("agents.resume", json!({"id":id}));
    assert!(wait(|| owner
        .transcript(&id)
        .to_string()
        .contains("resumed reply")));
    let records = prompts(&world, &id, 2);
    assert_eq!(records.len(), 1);
    check_prompt(&records[0], "keep for resume", "steer");
}

#[test]
fn child_delivery_relaunch_preserves_dormant_input_until_explicit_send() {
    for (at_capacity, send_while_queued) in [(false, false), (true, false), (true, true)] {
        let mut world = World::sandbox();
        if at_capacity {
            world.config("[limits]\nmax_running = 1\n");
        }
        let compact_gate = world.pi_gate("hold compaction before park");
        let abort_gate = world.pi_gate("park abort received");
        world.expect_case("worker", vec![
            json!({"expect":{"type":"compact"},"emit":[compact_start("manual"),{"wait":compact_gate.path()},
                {"record":{"type":"compaction_end","reason":"manual","aborted":true}},
                {"reply":{"success":false,"error":"compaction cancelled"}}
            ]}),
            json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
            json!({"expect":{"type":"abort"},"emit":[{"wait":abort_gate.path()},{"reply":{"success":true}}]}),
        ]);
        let child_gate = world.pi_gate("hold child settlement until parent parks");
        let mut child_turn = pi_text_exchange("gated child task", "only the child result");
        child_turn["emit"]
            .as_array_mut()
            .unwrap()
            .insert(3, json!({"wait":child_gate.path()}));
        world.expect_case("worker", vec![child_turn]);
        world.start_daemon(&[]);
        let parent = worker(&world);
        let mut owner = world.client();
        let blocker = at_capacity.then(|| {
            owner.id(
                "agents.spawn",
                json!({"cwd":world.path("work"),"role":"worker","name":"blocker"}),
            )
        });
        if let Some(blocker) = &blocker {
            owner.idle(blocker);
        }
        let mut parent_client = world.agent_client(&parent);
        let child = parent_client.spawn_named(&world.path("work"), "gated child task", "child");
        let release_child = child_gate.wait_for_peer();
        let compact = compact(&world, &parent);
        let release_compact = compact_gate.wait_for_peer();
        assert_eq!(
            send(&mut owner, &parent, "dormant  owner input", "auto"),
            "queued"
        );
        let (mut parker, parked_id) = (world.client(), parent.clone());
        let park =
            thread::spawn(move || parker.ok("agents.stop", json!({"id":parked_id,"mode":"park"})));
        abort_gate.release();
        release_compact.release();
        assert!(compact.join().unwrap().is_err());
        park.join().unwrap();
        assert_eq!(owner.row(&parent)["lifecycle"]["state"], "parked");
        let child_markup = format!(
            "<agent-result id=\"{child}\" name=\"child\" turn=\"1\" status=\"done\">\nonly the child result\n</agent-result>"
        );
        let mut push = pi_text_exchange(&child_markup, "child push alone received");
        push["expect"]["streamingBehavior"] = json!("followUp");
        world.expect_case("worker", vec![push]);
        let capacity_gate = world.pi_gate("hold a slot across child settlement");
        let release_capacity = blocker.map(|blocker| {
            let mut turn = pi_text_exchange("occupy capacity", "slot released");
            turn["emit"]
                .as_array_mut()
                .unwrap()
                .insert(3, json!({"wait":capacity_gate.path()}));
            world.expect_case("worker", vec![turn]);
            assert_eq!(
                send(&mut owner, &blocker, "occupy capacity", "auto"),
                "sent"
            );
            let release = capacity_gate.wait_for_peer();
            owner.until(&blocker, "holding capacity", |r| r["status"] == "thinking");
            release
        });
        world.expect_case(
            "worker",
            vec![pi_text_exchange(
                "dormant  owner input",
                "held owner answer",
            )],
        );
        world.expect_case(
            "worker",
            vec![pi_text_exchange("explicit new text", "new owner answer")],
        );
        release_child.release();
        if let Some(release) = release_capacity {
            owner.until(&parent, "automatic relaunch queued", |r| {
                r["lifecycle"]["state"] == "queued"
            });
            assert_eq!(owner.row(&parent)["held"], 1);
            assert!(!world.agent_dir(&parent).join("events.2.log").exists());
            if send_while_queued {
                assert_eq!(
                    send(&mut owner, &parent, "explicit new text", "auto"),
                    "queued"
                );
                assert!(owner.row(&parent).get("held").is_none());
            }
            release.release();
        }
        assert!(wait(|| owner
            .transcript(&parent)
            .to_string()
            .contains("child push alone received")));
        owner.idle(&parent);
        let first_owner_prompt = if send_while_queued {
            assert_eq!(prompts(&world, &parent, 2)[2]["message"], child_markup);
            0
        } else {
            let native = prompts(&world, &parent, 2);
            assert_eq!(native.len(), 1);
            assert_eq!(native[0]["message"], child_markup);
            assert_eq!(owner.row(&parent)["held"], 1);
            assert_eq!(
                send(&mut owner, &parent, "explicit new text", "auto"),
                "sent"
            );
            1
        };
        assert!(wait(|| owner
            .transcript(&parent)
            .to_string()
            .contains("new owner answer")));
        let native = prompts(&world, &parent, 2);
        assert_eq!(native.len(), 3);
        check_prompt(&native[first_owner_prompt], "dormant  owner input", "steer");
        check_prompt(
            &native[first_owner_prompt + 1],
            "explicit new text",
            "steer",
        );
    }
}

#[test]
fn manual_compaction_does_not_overtake_an_existing_slash_preflight() {
    let mut world = World::sandbox();
    let gate = world.pi_gate("slash discovery still pending");
    let mut probes = pi_telemetry().as_array().unwrap().clone();
    probes.retain(|probe| probe["expect"]["type"] != "get_commands");
    world.scripted_role("worker", json!({"reusable":probes,"steps":[
        {"expect":{"type":"get_commands"},"emit":[{"wait":gate.path()},
            {"reply":{"success":true,"data":{"commands":[{"name":"panel","description":"requires Pi's TUI","source":"extension"}]}}}
        ]}
    ]}));
    world.start_daemon(&[]);
    let id = worker(&world);
    let (mut slash_client, slash_id) = (world.client(), id.clone());
    let slash = thread::spawn(move || {
        slash_client.request("agents.send", json!({"id":slash_id,"text":"/panel"}))
    });
    let release = gate.wait_for_peer();
    let error = world
        .client()
        .request("agents.compact", json!({"id":id}))
        .unwrap_err();
    assert!(error["message"].as_str().unwrap().contains("busy"));
    assert!(
        !journal(&world, &id, 1)
            .iter()
            .any(|record| record["type"] == "compact")
    );
    release.release();
    assert!(
        slash.join().unwrap().unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("needs Pi's TUI")
    );
    world.check_script_exit("w");
}

#[test]
fn native_refusal_holds_the_exact_head_and_tail_for_explicit_retry() {
    let mut world = World::sandbox();
    let gate = world.pi_gate("before definite refusal");
    scripted(
        &world,
        vec![
            json!({"expect":{"type":"compact"},"emit":[compact_start("manual"),{"wait":gate.path()},compact_end("manual",false),{"reply":{"success":true,"data":{}}}]}),
            json!({"expect":{"type":"prompt","message":"refused head","streamingBehavior":"steer"},"emit":[{"reply":{"success":false,"error":"authentication required"}}]}),
        ],
    );
    world.start_daemon(&[]);
    let id = worker(&world);
    let mut owner = world.client();
    let compact = compact(&world, &id);
    let release = gate.wait_for_peer();
    assert_eq!(send(&mut owner, &id, "refused head", "auto"), "queued");
    assert_eq!(send(&mut owner, &id, "unsent tail", "follow_up"), "queued");
    release.release();
    compact.join().unwrap().unwrap();
    assert!(wait(|| owner
        .transcript(&id)
        .to_string()
        .contains("authentication required")
        && owner.row(&id)["held"] == 2));
    let rows = sql(
        &world,
        &format!("SELECT prompts FROM held_prompts WHERE agent_id = '{id}'"),
    );
    let held: Value = serde_json::from_str(rows[0][0].as_str().unwrap()).unwrap();
    assert_eq!(
        held,
        json!([
            {"text":"refused head", "mode":"auto", "origin":"human"},
            {"text":"unsent tail", "mode":"follow_up", "origin":"human"},
        ])
    );
    assert_eq!(prompts(&world, &id, 1).len(), 1);
    world.check_script_exit("w");
}

#[test]
fn ambiguous_native_delivery_does_not_replay_head_and_preserves_unsent_tail() {
    let mut world = World::sandbox();
    let gate = world.pi_gate("before ambiguous head dispatch");
    scripted(
        &world,
        vec![
            json!({"expect":{"type":"compact"},"emit":[compact_start("manual"),{"wait":gate.path()},compact_end("manual",false),{"reply":{"success":true,"data":{}}}]}),
            json!({"expect":{"type":"prompt","message":"possibly consumed","streamingBehavior":"steer"},"disconnect":true}),
        ],
    );
    world.start_daemon(&[]);
    let id = worker(&world);
    let mut owner = world.client();
    let compact = compact(&world, &id);
    let release = gate.wait_for_peer();
    assert_eq!(send(&mut owner, &id, "possibly consumed", "auto"), "queued");
    assert_eq!(send(&mut owner, &id, "never attempted", "auto"), "queued");
    release.release();
    compact.join().unwrap().unwrap();
    owner.until(&id, "writer exited with only unsent tail held", |row| {
        row["lifecycle"]["state"] != "running" && row["held"] == 1
    });
    let old = prompts(&world, &id, 1);
    assert_eq!(old.len(), 1);
    check_prompt(&old[0], "possibly consumed", "steer");
    owner.ok("daemon.shutdown", json!({}));
    drop(owner);
    assert!(world.daemon.take().unwrap().wait().unwrap().success());
    // No launch or input is replayed on daemon restart.
    scripted(&world, Vec::new());
    world.start_daemon(&[]);
    let mut owner = world.client();
    assert_eq!(owner.row(&id)["held"], 1);
    assert!(!world.agent_dir(&id).join("events.2.log").exists());
}
