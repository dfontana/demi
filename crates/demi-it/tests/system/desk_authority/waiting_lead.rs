//! A native wait is a live turn even though it frees a scheduling slot.
//! Keep both scripted writers blocked until the owner sees the new handler.
use super::*;
use crate::common::pi_pid;

fn pause(world: &World, task: &str, result: &str) -> PiGate {
    let gate = world.pi_gate(task);
    let mut exchange = pi_text_exchange(task, result);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    world.expect_case("worker", vec![exchange]);
    gate
}

fn wait_on(mut client: Client, worker: &str) -> std::thread::JoinHandle<Value> {
    let worker = worker.to_owned();
    std::thread::spawn(move || client.ok("agents.wait", json!({"ids":[worker],"timeoutMs":12000})))
}

#[test]
fn waiting_lead_and_fixture_keep_their_writers_after_live_handback() {
    let (mut world, mut owner, director) = setup();
    let lead = spawn_lead(&world, &director, LEAD, None);
    owner.idle(&lead);
    let mut tui = mobile(&world);
    look(&mut tui);
    take(&mut tui, &mut owner, &lead, &director, &[]);
    let lead_gate = pause(&world, "Check fixture", "Private conclusion");
    owner.ok(
        "agents.send",
        json!({"id":lead,"text":"Check fixture","authority":{"leadId":lead,"revision":1}}),
    );
    let release_lead = lead_gate.wait_for_peer();
    let gate = pause(&world, "Build fixture", "Private fixture ready");
    let child = spawn_lead(&world, &lead, "Fixture", Some("Build fixture"));
    let release_child = gate.wait_for_peer();
    owner.until(&child, "fixture worker is active", |r| {
        r["status"] == "thinking"
    });
    let pids = [pi_pid(&world, &lead, 1), pi_pid(&world, &child, 1)];
    let claim = wait_on(world.agent_client(&lead), &child);
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert!(!claim.is_finished());
    live_handback_project(&mut tui, LEAD);
    show(&mut tui, "Handed back Atlas.");
    let handback = state(&mut owner, &lead);
    assert_eq!(
        handback["authority"],
        authority(&lead, &director, 2, "director")
    );
    assert_eq!(handback["receipt"]["disposition"]["status"], "applied");
    assert_eq!([pi_pid(&world, &lead, 1), pi_pid(&world, &child, 1)], pids);
    assert!(!claim.is_finished());
    let mut parent = world.agent_client(&director);
    let attempted = parent
        .request("agents.send", json!({"id":lead,"text":"Do not interrupt"}))
        .unwrap_err();
    assert_eq!(attempted["noEffect"], "refused");
    release_child.release();
    let result = claim.join().unwrap();
    assert_eq!(result["deliveries"][0]["text"], "Private fixture ready");
    owner.idle(&child);
    release_lead.release();
    owner.idle(&lead);
    assert_eq!(
        owner.ok("agents.result", json!({"id":lead}))["text"],
        "Private conclusion"
    );
    for id in [&lead, &child] {
        assert!(parent.ok("agents.result", json!({"id":id})).is_null());
        assert!(parent.request("transcript.get", json!({"id":id})).is_err());
        let input = model_inputs(&world, id, 1);
        assert_eq!(input.len(), 1, "native input was replayed: {input:?}");
        assert!(!world.agent_dir(id).join("events.2.log").exists());
    }
    assert!(model_inputs(&world, &director, 1).is_empty());
    tui.quit();
    world.stop_daemon();
}

#[test]
fn archived_answer_takes_the_project_without_repeating_or_forwarding_the_answer() {
    let (mut world, mut owner, director) = setup();
    let hold = hold_director(&world, &mut owner, &director);
    let release = hold.wait_for_peer();
    ask_atlas(&world, TASK);
    let lead = spawn_lead(&world, &director, LEAD, Some(TASK));
    let request = pending_atlas(&mut owner, &lead);
    let mut tui = mobile(&world);
    tui.key(b" i");
    show(&mut tui, QUESTION);
    tui.key(b"\r");
    answer(&mut tui, "Handler: director · delegated");
    owner.idle(&lead);
    assert_exact_answer(&world, &lead, TASK);
    let queued = state(&mut owner, &lead);
    assert_eq!(queued["queuedNoticeIds"], json!([request["id"]]));
    assert_eq!(
        queued["authority"],
        authority(&lead, &director, 0, "director")
    );
    tui.key(ESC);
    show(&mut tui, "To director");
    look(&mut tui);
    tui.key(b" pc");
    show(&mut tui, "review archive & take");
    tui.key(b"a");
    show(&mut tui, "Archive replies and take over?");
    show(&mut tui, "permanently removes the queued reply text");
    show(&mut tui, "Enter archive & take");
    assert_eq!(state(&mut owner, &lead), queued);
    tui.key(b"\r");
    show(&mut tui, "Took over Atlas.");
    let applied = state(&mut owner, &lead);
    assert_eq!(
        applied["authority"],
        authority(&lead, &director, 1, "owner")
    );
    assert!(applied.get("queuedNoticeIds").is_none());
    assert!(
        owner
            .ok("requests.list", json!({}))
            .as_array()
            .unwrap()
            .is_empty()
    );
    release.release();
    owner.idle(&director);
    assert_exact_answer(&world, &lead, TASK);
    assert_eq!(model_inputs(&world, &director, 1).len(), 1);
    tui.quit();
    world.stop_daemon();
}

#[test]
fn capacity_admission_releases_take_before_the_lead_finishes() {
    let mut world = World::socket_only();
    world.config("[limits]\nmax_running = 1\n");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let gate = pause(&world, "Hold slot", "Slot free");
    let holder = owner.spawn(&world.path("work"), "Hold slot");
    let release = gate.wait_for_peer();
    owner.until(&holder, "holder is busy", |r| r["status"] == "thinking");
    let gate = pause(&world, TASK, FINISHED);
    let lead = spawn_lead(&world, &director, LEAD, Some(TASK));
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "queued");
    release.release();
    owner.idle(&holder);
    let release = gate.wait_for_peer();
    owner.until(&lead, "capacity-admitted lead is busy", |r| {
        r["status"] == "thinking"
    });
    let attempt=owner.ok("project.takeQuiet",json!({"leadId":lead,"directorId":director,"expectedRevision":0,"operationId":"01M9TH7A28JVDZ30P89K9R0036"}));
    assert_eq!(attempt["disposition"]["status"], "applied", "{attempt}");
    let claim = wait_on(world.client(), &lead);
    release.release();
    assert_eq!(claim.join().unwrap()["deliveries"][0]["text"], FINISHED);
    owner.idle(&lead);
    assert_eq!(model_inputs(&world, &lead, 1).len(), 1);
    assert!(model_inputs(&world, &director, 1).is_empty());
    world.stop_daemon();
}
