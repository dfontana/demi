//! Real daemon tests for grants, queued input, and writer restart.

use std::thread;

use serde_json::{Value, json};

use super::review::{
    RevisionRequest, edition_receipt, exchange, execution_id, execution_marker, transcript_has,
    tui_client, wait_execution,
};
use super::{Shelf, publication, publish, stage_file};
use crate::common::{World, ensure_director, wait};

const KEY: &str = "snapshot";
const ENTRY: &str = "brief.md";

fn launch() -> (World, Shelf, String) {
    let mut world = World::socket_only();
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = ensure_director(&mut owner);
    owner.idle(&id);
    (world, shelf, id)
}

fn params(title: &str, execution: &str) -> Value {
    let mut p = publication(KEY, title, &[ENTRY]);
    p["execution"] = json!(execution);
    p
}

#[test]
fn busy_revision_waits_for_consumption_then_two_publications_cannot_both_advance() {
    let (world, shelf, id) = launch();
    stage_file(&world, &id, KEY, ENTRY, "First edition.\n");
    let first = publish(&world, &id, KEY, "Original", &[ENTRY]);
    let mut catalog = tui_client(&world).0;
    let receipt = edition_receipt(&mut catalog, &first["receipt"]);
    let url = receipt["url"].as_str().unwrap();
    let mut owner = world.client();
    let unrelated = "Prepare the meeting, without changing the review.";
    let mut busy = exchange(unrelated, "Unused", "steer");
    busy["emit"].as_array_mut().unwrap().truncate(4);
    world.expect_case("director", vec![busy]);
    owner.ok("agents.send", json!({"id":id,"text":unrelated}));
    assert!(wait(|| transcript_has(
        &mut owner,
        &id,
        "user_message_chunk",
        unrelated
    )));

    let request = RevisionRequest::on_first_node(&receipt, "First edition.", "Add the checkpoint.");
    let prompt = request.input();
    let wrong = execution_id();
    let right = execution_id();
    let consume = world.pi_gate("revision is queued behind an unrelated execution");
    let complete =
        world.pi_gate("revision execution active after queue removal and user consumption");
    let answer = "Added the checkpoint.";
    let exchanged = exchange(&prompt, answer, "followUp");
    let emit = exchanged["emit"].as_array().unwrap();
    let mut events = vec![
        json!({"record":{"type":"queue_update","steering":[],"followUp":[prompt]}}),
        json!({"reply":{"success":true,"data":{"disposition":"queued"}}}),
        execution_marker("start", &wrong),
        json!({"wait":consume.path()}),
        execution_marker("end", &wrong),
        json!({"record":{"type":"queue_update","steering":[],"followUp":[]}}),
    ];
    events.extend_from_slice(&emit[2..4]); // paired user start/end, no second agent_start
    events.extend([
        execution_marker("start", &right),
        json!({"wait":complete.path()}),
        execution_marker("end", &right),
    ]);
    events.extend_from_slice(&emit[4..]);
    world.expect_case(
        "director",
        vec![json!({"expect":exchanged["expect"],"emit":events})],
    );
    let feedback_receipt = request.submit(&shelf);
    wait_execution(&world, &mut owner, &id, &wrong);
    assert!(!transcript_has(
        &mut owner,
        &id,
        "user_message_chunk",
        &prompt
    ));
    stage_file(&world, &id, KEY, ENTRY, "Second edition checkpoint.\n");
    assert!(
        world
            .agent_client(&id)
            .request("artifacts.publish", params("Too early", &wrong))
            .is_err()
    );
    assert!(shelf.get(shelf.path(url), 200).contains("First edition."));

    consume.release();
    wait_execution(&world, &mut owner, &id, &right);
    assert!(transcript_has(
        &mut owner,
        &id,
        "user_message_chunk",
        &prompt
    ));
    assert!(
        world
            .agent_client(&id)
            .request("artifacts.publish", params("Wrong execution", &wrong))
            .is_err()
    );
    let mut left = world.agent_client(&id);
    let mut right_client = world.agent_client(&id);
    let (a, b) = thread::scope(|scope| {
        let a = scope.spawn(|| left.request("artifacts.publish", params("Competing A", &right)));
        let b = scope
            .spawn(|| right_client.request("artifacts.publish", params("Competing B", &right)));
        (a.join().unwrap(), b.join().unwrap())
    });
    let revised = match (a, b) {
        (Ok(result), Err(_)) | (Err(_), Ok(result)) => result,
        other => panic!("exactly one changed publication must commit: {other:?}"),
    };
    assert_eq!(revised["created"], false);
    assert_eq!(revised["receipt"]["url"], url);
    let current = edition_receipt(&mut catalog, &revised["receipt"]);
    assert_eq!(current["publication"]["edition"], 2);
    assert_eq!(
        current["publication"]["instance"],
        receipt["publication"]["instance"]
    );
    // Existing feedback stays readable, but a new request on the old edition
    // must not retarget. This payload would have been valid on edition one.
    assert_eq!(request.submit(&shelf), feedback_receipt);
    let stale = RevisionRequest::on_first_node(&receipt, "First edition.", "Do not retarget this.");
    assert_eq!(stale.post(&shelf, 409), b"Check the review.\n");
    assert!(!transcript_has(
        &mut owner,
        &id,
        "user_message_chunk",
        &stale.input()
    ));
    assert_eq!(edition_receipt(&mut catalog, &revised["receipt"]), current);
    assert!(
        shelf
            .get(shelf.path(url), 200)
            .contains("Second edition checkpoint.")
    );
    complete.release();
    owner.idle(&id);
    assert!(!world.agent_dir(&id).join("events.2.log").exists());
}

#[test]
fn restart_does_not_replay_a_consumed_request_or_recover_its_execution_grant() {
    let (mut world, shelf, id) = launch();
    stage_file(&world, &id, KEY, ENTRY, "Original review.\n");
    let first = publish(&world, &id, KEY, "Original", &[ENTRY]);
    let receipt = edition_receipt(&mut tui_client(&world).0, &first["receipt"]);
    let url = receipt["url"].as_str().unwrap();
    let mut owner = world.client();
    let request = RevisionRequest::on_first_node(
        &receipt,
        "Original review.",
        "Revise before the daemon restarts.",
    );
    let prompt = request.input();
    let execution = execution_id();
    let mut open = exchange(&prompt, "Unused", "followUp");
    let emit = open["emit"].as_array_mut().unwrap();
    emit.truncate(4);
    emit.push(execution_marker("start", &execution));
    world.expect_case("director", vec![open]);
    let feedback_receipt = request.submit(&shelf);
    wait_execution(&world, &mut owner, &id, &execution);
    assert!(transcript_has(
        &mut owner,
        &id,
        "user_message_chunk",
        &prompt
    ));

    let first_pid = crate::common::pi_pid(&world, &id, 1);
    // Unregister the old request from the next fake so a replay cannot appear
    // successful merely because the test recognises its input text.
    world.scripted_role(
        "director",
        json!({"reusable":crate::common::pi_telemetry(),"cases":[]}),
    );
    world.restart();
    crate::common::wait_for_child_exit(first_pid);
    let mut owner = world.client();
    let mut catalog = tui_client(&world).0;
    assert_eq!(edition_receipt(&mut catalog, &first["receipt"]), receipt);
    assert_eq!(request.submit(&shelf), feedback_receipt);
    assert!(
        !world.agent_dir(&id).join("events.2.log").exists(),
        "restart must not start a writer or replay the request"
    );

    // A new writer consuming identical visible text as ordinary owner input
    // still has no grant. Even an identical start marker cannot resurrect it.
    let finished = world.pi_gate("new writer attempted a publish with the old id");
    let resumed = crate::common::restored_resume_text(
        &world,
        &id,
        "its process ended: demid stopped while the harness was running",
    );
    let wire = format!("{resumed}\n\n{prompt}");
    let mut new = exchange(&wire, "This is an ordinary prompt.", "steer");
    new["emit"].as_array_mut().unwrap().splice(
        4..4,
        [
            execution_marker("start", &execution),
            json!({"wait":finished.path()}),
            execution_marker("end", &execution),
        ],
    );
    world.expect_case("director", vec![new]);
    owner.ok("agents.send", json!({"id":id,"text":prompt}));
    wait_execution(&world, &mut owner, &id, &execution);
    stage_file(
        &world,
        &id,
        KEY,
        ENTRY,
        "Uncommitted change after restart.\n",
    );
    assert!(
        world
            .agent_client(&id)
            .request("artifacts.publish", params("Must not replace", &execution))
            .is_err()
    );
    assert!(shelf.get(shelf.path(url), 200).contains("Original review."));
    assert_eq!(edition_receipt(&mut catalog, &first["receipt"]), receipt);
    finished.release();
    owner.idle(&id);
    assert!(!world.agent_dir(&id).join("events.3.log").exists());
    world.stop_daemon();
}
