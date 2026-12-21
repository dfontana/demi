use super::*;

const PRIVATE_TASK: &str = "Owner-only inspection";
const PRIVATE_RESULT: &str = "Private findings must not reach the director.";
const SHARED_TASK: &str = "Continue with shared follow-up";
const SHARED_RESULT: &str = "Shared follow-up is complete.";

fn terminal(world: &World, rows: u16, columns: u16) -> TuiPty {
    let mut tui = TuiPty::spawn(world, rows, columns, &[("TERM", "xterm-256color")]);
    show(&mut tui, "To director");
    tui
}

fn assert_handback_copy(tui: &mut TuiPty) {
    tui.wait_for("complete live handback consequence is painted", WAIT, |t| {
        let rows = normalized_screen(t);
        rows.contains("Hand back")
            && rows.contains("director reuses this context")
            && rows.contains("Private replies and open decisions stay with you.")
    });
}

fn gated_exchange(world: &World, input: &str, output: &str) -> (Value, PiGate) {
    let gate = world.pi_gate(input);
    let mut exchange = pi_text_exchange(input, output);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    (exchange, gate)
}

fn pending_wait(
    world: &World,
    caller: &str,
    agent: &str,
) -> std::thread::JoinHandle<Result<Value, Value>> {
    let mut client = world.agent_client(caller);
    let agent = agent.to_owned();
    let handle = std::thread::spawn(move || {
        client.request("agents.wait", json!({"ids":[agent],"timeoutMs":12000}))
    });
    std::thread::sleep(std::time::Duration::from_millis(180));
    assert!(
        !handle.is_finished(),
        "the result wait should still be pending"
    );
    handle
}

#[test]
fn terminal_tui_hello_preserves_owner_handoff_rights_without_bridge_registration() {
    use demi_protocol::{PROTOCOL_VERSION, daemon::TUI_ALERTS_CAPABILITY};

    let (world, mut owner, director) = setup();
    let lead = spawn_lead(&world, &director, LEAD, None);
    owner.idle(&lead);
    let hello = |kind, agent: Option<&str>| {
        let mut client = Client::connect(&world.runtime().join("demid.sock"));
        let info = client.ok(
            "hello",
            json!({"client":kind,"protocolVersion":PROTOCOL_VERSION,"agentId":agent,
                "panelLaunch":1,"bridgeCoordination":true}),
        );
        (client, info["capabilities"].as_array().unwrap().clone())
    };
    let (_, mut expected) = hello("tui", None);
    expected.insert(0, json!(TUI_ALERTS_CAPABILITY));
    let (mut tui, caps) = hello("terminal_tui", None);
    // Capability order is not part of the wire contract.
    assert_eq!(caps.len(), expected.len());
    assert!(expected.iter().all(|cap| caps.contains(cap)));
    tui.ok(
        "tui.presence",
        json!({"visible":true,"focusedAgentId":lead}),
    );
    tui.ok("events.subscribe", json!({}));

    let (mut bridge, bridge_caps) = hello("bridge", Some(&lead));
    let report = json!({"launch":1});
    assert_eq!(
        bridge.ok("bridge.reportCheck", report.clone())["authority"],
        authority(&lead, &director, 0, "director")
    );
    let (mut bound, bound_caps) = hello("terminal_tui", Some(&lead));
    assert!(
        bound
            .request("tui.alerts.subscribe", json!({"onlyWhen":"unfocused"}))
            .is_err()
    );
    for client in [&mut tui, &mut bound] {
        let error = client
            .request("bridge.reportCheck", report.clone())
            .unwrap_err();
        assert_eq!(error["message"], "not a headless bridge");
    }
    // Bound terminal hello did not replace this same agent's legitimate bridge.
    bridge.ok("bridge.reportCheck", report);

    assert_eq!(
        state(&mut tui, &lead)["authority"],
        authority(&lead, &director, 0, "director")
    );
    let take = tui.ok(
        "project.takeQuiet",
        json!({"directorId":director,"leadId":lead,
        "expectedRevision":0,"operationId":"01M9TH7A28JVDZ30P89K9R0001"}),
    );
    assert_eq!(take["authority"], authority(&lead, &director, 1, "owner"));
    let op = "01M9TH7A28JVDZ30P89K9R0002";
    let handback =
        json!({"directorId":director,"leadId":lead,"expectedRevision":1,"operationId":op});
    for (client, caps) in [(&mut bridge, bridge_caps), (&mut bound, bound_caps)] {
        assert!(!caps.contains(&json!(TUI_ALERTS_CAPABILITY)));
        assert!(!caps.contains(&json!(demi_protocol::authority::LIVE_HANDOFF_CAPABILITY)));
        for (method, params) in [
            ("project.authority", json!({"leadId":lead})),
            ("project.handbackLive", handback.clone()),
        ] {
            let error = client.request(method, params).unwrap_err();
            assert_eq!(error["noEffect"], "refused", "{method}: {error}");
        }
        assert!(client.request("events.subscribe", json!({})).is_err());
        assert!(
            client
                .request("tui.presence", json!({"visible":true}))
                .is_err()
        );
    }
    assert_eq!(state(&mut tui, &lead)["authority"], take["authority"]);
    let receipt = tui.ok("project.handbackLive", handback);
    assert_eq!(receipt["disposition"]["status"], "applied");
    assert_eq!(
        receipt["authority"],
        authority(&lead, &director, 2, "director")
    );
    assert_eq!(
        tui.ok("project.authority", json!({"leadId":lead,"operationId":op}))["receipt"],
        receipt
    );
}

#[test]
fn live_handback_is_inline_and_preserves_draft_at_narrow_and_wide_widths() {
    for (rows, columns) in [(28, 54), (24, 120)] {
        let (mut world, mut owner, director) = setup();
        let lead = spawn_lead(&world, &director, LEAD, None);
        owner.idle(&lead);
        let mut tui = terminal(&world, rows, columns);
        look(&mut tui);
        let taken = take(&mut tui, &mut owner, &lead, &director, &[]);
        assert_eq!(taken["authority"], authority(&lead, &director, 1, "owner"));

        tui.key(b"i");
        tui.paste(DRAFT.as_bytes());
        show(&mut tui, DRAFT);
        tui.key(ESC);
        paint_toggle_target(&mut tui, "Hand back", LEAD);
        assert_handback_copy(&mut tui);
        assert_eq!(
            state(&mut owner, &lead)["authority"],
            authority(&lead, &director, 1, "owner"),
            "painting or canceling the menu must not transfer authority"
        );
        tui.key(ESC);
        show(&mut tui, "To Atlas");
        show(&mut tui, DRAFT);
        assert_eq!(model_inputs(&world, &lead, 1).len(), 0);

        live_handback_project(&mut tui, LEAD);
        show(&mut tui, "Handed back Atlas.");
        show(&mut tui, "Director handling");
        show(&mut tui, "Shared reply");
        show(&mut tui, DRAFT);
        let handed_back = state(&mut owner, &lead);
        assert_eq!(
            handed_back["authority"],
            authority(&lead, &director, 2, "director")
        );
        assert_eq!(
            handed_back["receipt"]["authority"],
            handed_back["authority"]
        );
        assert_eq!(
            handed_back["receipt"]["disposition"],
            json!({"status":"applied"})
        );
        assert_eq!(handed_back["pendingRequests"], json!([]));
        assert!(
            model_inputs(&world, &lead, 1).is_empty(),
            "draft was sent during handback"
        );
        assert!(model_inputs(&world, &director, 1).is_empty());

        tui.quit();
        world.check_script_exit(LEAD);
        owner.idle(&director);
        world.stop_daemon();
    }
}

#[test]
fn live_handback_fences_waiters_and_keeps_private_settlements_out_of_shared_work() {
    for (rows, columns) in [(28, 54), (24, 120)] {
        protected_send_journey(rows, columns);
    }
}

fn protected_send_journey(rows: u16, columns: u16) {
    let (mut world, mut owner, director) = setup();
    let lead = spawn_lead(&world, &director, LEAD, None);
    owner.idle(&lead);
    let mut tui = terminal(&world, rows, columns);
    look(&mut tui);

    let director_wait = pending_wait(&world, &director, &lead);
    let taken = take(&mut tui, &mut owner, &lead, &director, &[]);
    assert_eq!(taken["authority"], authority(&lead, &director, 1, "owner"));
    let stale_wait = director_wait.join().unwrap().unwrap_err();
    assert!(
        stale_wait["message"]
            .as_str()
            .unwrap_or_default()
            .contains("authority changed"),
        "Take must fence a pending director wait: {stale_wait}"
    );

    let (private_exchange, private_gate) = gated_exchange(&world, PRIVATE_TASK, PRIVATE_RESULT);
    let (shared_exchange, shared_gate) = gated_exchange(&world, SHARED_TASK, SHARED_RESULT);
    world.expect_case("worker", vec![private_exchange, shared_exchange]);
    assert!(tui.shown("You handling"));
    attempt_prompt(&mut tui, PRIVATE_TASK);
    owner.until(&lead, "owner-authored work starts", |row| {
        row["status"] == "thinking"
    });
    let finish_private = private_gate.wait_for_peer();
    tui.key(ESC);
    show(&mut tui, "To Atlas");
    let during_private = state(&mut owner, &lead);
    assert_eq!(
        during_private["authority"],
        authority(&lead, &director, 1, "owner"),
        "ordinary owner Send must not silently hand back: {}",
        tui.screen()
    );
    assert_eq!(model_inputs(&world, &lead, 1).len(), 1);

    // Keep a second draft across handback while the first owner turn is still
    // active. The director can handle future work, but cannot send into this
    // protected member until its private turn settles.
    tui.key(b"i");
    tui.paste(SHARED_TASK.as_bytes());
    show(&mut tui, SHARED_TASK);
    tui.key(ESC);
    show(&mut tui, "To Atlas");
    live_handback_project(&mut tui, LEAD);
    show(&mut tui, "Handed back Atlas.");
    show(&mut tui, "Director handling");
    show(&mut tui, "Shared reply");
    show(&mut tui, SHARED_TASK);
    let handed_back = state(&mut owner, &lead);
    assert_eq!(
        handed_back["authority"],
        authority(&lead, &director, 2, "director")
    );

    // An apparently running worker is not permission to request file bytes:
    // its still-private turn cannot accept new shared work.
    let row = owner.row(&lead);
    assert_eq!(row["lifecycle"]["state"], "running");
    assert!(row.get("attachmentWriter").is_none());
    // A director wait after handback cannot claim the still-active private
    // turn. A protected-member Send is refused without losing its draft.
    let shared_wait = pending_wait(&world, &director, &lead);
    tui.key(b"i");
    tui.key(b"\r");
    show(&mut tui, "retry after private run");
    show(&mut tui, SHARED_TASK);
    assert_eq!(model_inputs(&world, &lead, 1).len(), 1);
    tui.key(ESC);
    show(&mut tui, "To Atlas");

    finish_private.release();
    owner.idle(&lead);
    std::thread::sleep(std::time::Duration::from_millis(180));
    assert!(
        !shared_wait.is_finished(),
        "settled private turn must not satisfy director wait"
    );
    let owner_private = owner.ok("agents.result", json!({"id":lead}));
    assert_eq!(
        owner_private["text"], PRIVATE_RESULT,
        "owner retains private result access"
    );

    // The retained draft can be sent once protected work has settled.
    tui.key(b"i");
    tui.key(b"\r");
    owner.until(&lead, "delegated shared work starts", |row| {
        row["status"] == "thinking"
    });
    let finish_shared = shared_gate.wait_for_peer();
    finish_shared.release();
    owner.idle(&lead);
    let deliveries = shared_wait.join().unwrap().unwrap()["deliveries"]
        .as_array()
        .cloned()
        .expect("director wait delivers the new shared result");
    assert_eq!(
        deliveries.len(),
        1,
        "no private result may join the shared batch"
    );
    assert_eq!(deliveries[0]["text"], SHARED_RESULT);

    let inputs = model_inputs(&world, &lead, 1);
    assert_eq!(
        inputs.len(),
        2,
        "exactly the private and later shared sends reach Atlas"
    );
    assert_eq!(inputs[0]["message"], PRIVATE_TASK);
    assert_eq!(inputs[1]["message"], SHARED_TASK);
    assert!(
        inputs
            .iter()
            .all(|input| input.to_string().find(PRIVATE_RESULT).is_none()),
        "private settlement text must not be injected into a later turn"
    );
    assert!(
        model_inputs(&world, &director, 1)
            .iter()
            .all(|input| input.to_string().find(PRIVATE_RESULT).is_none()),
        "private settlement text must not be delivered to the director"
    );

    tui.quit();
    world.check_script_exit(LEAD);
    owner.idle(&director);
    world.stop_daemon();
}
