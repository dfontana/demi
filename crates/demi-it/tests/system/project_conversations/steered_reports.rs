//! The scripted peer mirrors the native Pi 1.10 ordering around tool turns
//! interrupted by two director steers and threshold compaction. The provider
//! and bridge events are simulated; checks, settlement, routing and PTY are real.

use super::*;

fn record(kind: &str, message: &Value) -> Value {
    json!({"record":{"type":kind,"message":message}})
}

fn steer_at_tool(
    records: &mut Vec<Value>,
    manifest: &mut Vec<Value>,
    at: u64,
    gate: &PiGate,
    input: &str,
) -> Value {
    let id = format!("read-{at}");
    let args = json!({"path":"fixture.txt"});
    let call = json!({"type":"toolCall","id":id,"name":"read","arguments":args});
    let assistant = json!({"role":"assistant","timestamp":at,"stopReason":"toolUse",
        "content":[call],"usage":{"input":10,"output":2}});
    let tool = json!({"role":"toolResult","timestamp":at+2,"toolCallId":id,"toolName":"read",
        "isError":false,"content":[{"type":"text","text":"Synthetic read."}]});
    let user = json!({"role":"user","timestamp":at+1,"content":[{"type":"text","text":input}]});
    manifest.extend([assistant.clone(), tool.clone(), user.clone()]);
    records.extend([
        record("message_start", &assistant),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":id,"toolName":"read","contentIndex":0}}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":call,"contentIndex":0}}}),
        record("message_end", &assistant),
        json!({"record":{"type":"tool_execution_start","toolCallId":id,"toolName":"read","args":args}}),
        json!({"wait":gate.path()}),
        json!({"record":{"type":"entry_appended","entry":{"type":"custom","customType":"todo",
            "id":format!("todo-{at}"),"parentId":id,"timestamp":"2026-06-01T12:00:00.000Z",
            "data":{"checked":true}}}}),
        json!({"record":{"type":"tool_execution_end","toolCallId":id,"toolName":"read","isError":false,
            "result":{"content":tool["content"]}}}),
        record("message_start", &tool),
        record("message_end", &tool),
        json!({"record":{"type":"turn_end","message":assistant,"toolResults":[tool]}}),
        json!({"record":{"type":"compaction_start","reason":"threshold"}}),
        json!({"record":{"type":"compaction_end","reason":"threshold","aborted":false,
            "willRetry":false,"result":{"summary":"Earlier checks","firstKeptEntryId":id,
            "tokensBefore":118000,"estimatedTokensAfter":24000,"usage":{},"details":{}}}}),
        json!({"record":{"type":"turn_start"}}),
        json!({"record":{"type":"queue_update","steering":[],"followUp":[]}}),
        record("message_start", &user),
        record("message_end", &user),
    ]);
    // Native queue publication comes before the correlated prompt receipt;
    // the emptied lane and in-run user event follow the tool's completion.
    json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":[
        {"record":{"type":"queue_update","steering":[input],"followUp":[]}},
        {"reply":{"success":true,"data":{"disposition":"queued"}}}
    ]})
}

fn run_steered(
    world: &World,
    owner: &mut Client,
    director: &mut Client,
    lead: &str,
    root: &str,
    turn: u32,
    output: &str,
) -> Value {
    let report = report_gate(world, owner, lead);
    let gates = [
        world.pi_gate("first lead tool"),
        world.pi_gate("second lead tool"),
    ];
    let prompt = format!("Check revision {turn}");
    let input = delegated_input(root, &prompt);
    let steers = [
        format!("Check the index for revision {turn}"),
        format!("Skip the optional appendix for revision {turn}"),
    ];
    let mut opening = director_exchange(&input, output, Some(u64::from(turn)));
    let records = opening["emit"].as_array_mut().unwrap();
    if turn == 1 {
        // The shim can journal the first Send before Pi's startup output.
        records.splice(
            0..0,
            [
                json!({"record":project_witness("ready", 0)}),
                json!({"record":{"type":"extension_ui_request","method":"setStatus",
                "id":"footer","statusKey":"tools","statusText":"Ready"}}),
            ],
        );
    }
    let first_assistant = records
        .iter()
        .position(|event| event["record"]["message"]["role"] == "assistant")
        .unwrap();
    let mut finish = records.split_off(first_assistant);
    let end = finish
        .iter()
        .position(|event| event["record"]["type"] == "agent_end")
        .unwrap();
    let at = finish[0]["record"]["message"]["timestamp"]
        .as_u64()
        .unwrap();
    for event in &mut finish[..end] {
        if event["record"]["message"]["role"] == "assistant" {
            event["record"]["message"]["timestamp"] = json!(at + 4);
        }
    }
    let assistant = finish[0]["record"]["message"].clone();
    let manifest = finish[end]["record"]["messages"].as_array_mut().unwrap();
    manifest.pop().unwrap();
    let queued: Vec<_> = steers
        .iter()
        .zip(&gates)
        .enumerate()
        .map(|(i, (steer, gate))| {
            steer_at_tool(
                records,
                manifest,
                at - 2 + 3 * (i as u64),
                gate,
                &delegated_input(root, steer),
            )
        })
        .collect();
    if turn == 2 {
        // Negative control: both RPCs really queued and ran, and the marker
        // still names the final text. Its run manifest is stale: the last
        // consumed input is absent. Do not make a second report receipt.
        manifest.pop().unwrap();
    }
    // The terminal assistant comes after both tool turns and both user pairs.
    manifest.push(assistant);
    finish.splice(
        end + 1..end + 1,
        [
            json!({"wait":report.gate.path()}),
            report_marker(world, &report.authority, turn, output),
        ],
    );
    records.extend(finish);
    world.expect_case("worker", [opening].into_iter().chain(queued).collect());

    director.ok("agents.send", json!({"id":lead,"text":prompt}));
    for (steer, gate) in steers.iter().zip(gates) {
        let finish_tool = gate.wait_for_peer();
        director.ok(
            "agents.send",
            json!({"id":lead,"text":steer,"mode":"steer"}),
        );
        owner.until(lead, "director steer has a correlated queue receipt", |row| {
            row["queued"] == json!([{"text":format!("from director: {steer}"),"origin":"director","followUp":false}])
        });
        finish_tool.release();
        let consumed = await_message(
            owner,
            lead,
            "user_message_chunk",
            &delegated_input(root, steer),
        );
        assert_eq!(consumed["_meta"]["demi"]["origin"], "director");
    }
    report.release();
    let reply = settled_reply(owner, lead, output);
    assert!(reply["_meta"]["demi"]["projectReplyTo"].is_null());
    assert!(owner.row(lead)["queued"].is_null());

    // The busy director can claim the ordinary result exactly once. Report
    // verification neither contextualizes the lead's own reply to a prompt
    // nor changes the original result bytes, route, or claim attribution.
    let claimed = director.ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}));
    assert_eq!(
        claimed["projectResult"],
        json!({"rootId":root,"leadId":lead})
    );
    assert_eq!(
        claimed["renderedResults"],
        result_prompt(lead, LEAD, turn, output)
    );
    assert!(claimed["ownerMessage"].is_null());
    let [delivery] = claimed["deliveries"].as_array().unwrap().as_slice() else {
        panic!("exactly one outer settlement expected: {claimed}");
    };
    assert_eq!(delivery["workerId"], lead);
    assert_eq!(delivery["parentId"], root);
    assert_eq!(delivery["status"], "done");
    assert_eq!(delivery["turn"], turn);
    assert_eq!(delivery["text"], output);
    assert_eq!(
        director.ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}))["deliveries"],
        json!([])
    );
    json!([turn, delivery["id"], reply["messageId"]])
}

#[test]
fn fresh_report_after_two_director_steers() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let mut director = world.agent_client(&root);
    // Hold the actual director's push lane while both ordinary results are
    // claimed. This run is outside Atlas's report eligibility branch.
    let finish_director = gate_before_assistant(
        &world,
        "director",
        director_exchange("Coordinate the checks", "Coordination finished.", None),
    );
    owner.ok(
        "agents.send",
        json!({"id":root,"text":"Coordinate the checks"}),
    );
    let finish_director = finish_director.wait_for_peer();
    owner.until(&root, "director is busy", |row| row["status"] == "thinking");

    let body = "The index checks out; the appendix was skipped.";
    let output = format!("Outcome: complete\n{body}");
    let verified = run_steered(&world, &mut owner, &mut director, &lead, &root, 1, &output);
    let updates = checkpoints(&mut owner, &root);
    assert_eq!(updates.as_array().unwrap().len(), 1);
    assert_eq!(
        updates[0]["scope"],
        json!({"directorId":root,"leadId":lead})
    );
    assert_eq!(updates[0]["latest"], verified[1]);
    assert_eq!(updates[0]["turn"], 1);
    let stale_body = "This is only an ordinary result.";
    let stale = run_steered(
        &world,
        &mut owner,
        &mut director,
        &lead,
        &root,
        2,
        &format!("Outcome: complete\n{stale_body}"),
    );
    finish_director.release();
    settled_reply(&mut owner, &root, "Coordination finished.");

    let results = common::sql(&world, &format!(
        "SELECT r.turn,r.id,r.source_message_id,json_extract(report.outcome,'$'),route.state
         FROM turn_results r LEFT JOIN project_report_receipts report ON report.result_id=r.id
         JOIN result_routes route ON route.result_id=r.id WHERE r.worker_id='{lead}' ORDER BY r.turn"
    ));
    assert_eq!(
        results,
        json!([
            [1, verified[1], verified[2], "complete", "claimed"],
            [2, stale[1], stale[2], null, "claimed"]
        ])
    );
    assert_eq!(checkpoints(&mut owner, &root), updates);

    let mut tui = open_tui(&world);
    show(&mut tui, "Updates 1");
    tui.key(b" u");
    tui.wait_for("Updates shows Atlas's verified turn only", WAIT, |t| {
        desk_page(t, "Updates") && t.shown("Turn 1") && t.shown(body) && !t.shown(stale_body)
    });
    tui.key(b"\r");
    tui.wait_for("exact Atlas report detail", WAIT, |t| {
        desk_page(t, "Updates / Atlas · Turn 1")
            && t.shown(body)
            && !t.shown("Outcome:")
            && t.shown("l Lead & ack")
    });
    assert_eq!(checkpoints(&mut owner, &root), updates);
    tui.key(b"l");
    wait_recipient(&mut tui, LEAD);
    tui.key(b" u");
    tui.wait_for(
        "acknowledging the exact excerpt clears Updates",
        WAIT,
        |t| desk_page(t, "Updates") && t.shown("No new reports."),
    );
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    assert_eq!(
        reply_seen(&history(&mut owner, &root, &lead), &output),
        Some(false)
    );
    assert!(tui.quit().success());
}
