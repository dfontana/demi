//! A confirmed lead-chat Send acknowledges only that lead's pending report.
use super::*;

const ATLAS_BODY: &str = "Index sample is verified.";
const BEACON_BODY: &str = "Footer checksum is verified.";

fn mobile(world: &World) -> TuiPty {
    let mut tui = TuiPty::spawn(world, 28, 54, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    tui
}

fn complete_report(
    world: &World,
    owner: &mut Client,
    root: &str,
    lead: &str,
    name: &str,
    body: &str,
) {
    let prompt = format!("Verify {name}'s sample");
    let report = format!("Outcome: complete\n{body}");
    let gate = gate_report(
        world,
        owner,
        lead,
        1,
        &delegated_input(root, &prompt),
        None,
        &report,
    );
    let summary = format!("Noted {name}.");
    declare_push(
        world,
        &result_prompt(lead, name, 1, &report),
        &summary,
        None,
    );
    delegate(world, root, lead, &prompt);
    gate.release();
    settled_reply(owner, root, &summary);
}

#[test]
fn confirmed_lead_send_catches_up_only_its_report_and_survives_restart() {
    let mut world = World::sandbox();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let repo = world.init_repo("atlas", "index", "sample\n", true);
    let atlas = world.agent_client(&root).id(
        "agents.spawn",
        json!({"role":"worker","name":LEAD,"cwd":repo,
            "workspace":{"kind":"isolated","base":"main"}}),
    );
    assert!(owner.idle(&atlas)["workspaceId"].is_string());
    let beacon = spawn_lead(&world, &root, OTHER);
    complete_report(&world, &mut owner, &root, &atlas, LEAD, ATLAS_BODY);
    complete_report(&world, &mut owner, &root, &beacon, OTHER, BEACON_BODY);

    let initial = checkpoints(&mut owner, &root);
    let reports = initial.as_array().expect("two pending report rows");
    assert_eq!(reports.len(), 2, "{initial}");
    let beacon_report = reports
        .iter()
        .find(|report| report["scope"]["leadId"] == beacon)
        .expect("Beacon's report is pending")
        .clone();
    assert!(
        reports
            .iter()
            .any(|report| report["scope"]["leadId"] == atlas)
    );
    let remaining = json!([beacon_report]);

    // This TUI keeps the exact Atlas excerpt frozen while another one acts.
    let mut frozen = mobile(&world);
    show(&mut frozen, "Updates 2");
    frozen.key(b" u");
    select_desk_row(&mut frozen, "Updates", LEAD);
    frozen.key(b"\r");
    frozen.wait_for("Atlas's exact report detail", WAIT, |t| {
        desk_page(t, "Updates / Atlas · Turn 1") && t.shown(ATLAS_BODY) && t.shown("Lead & ack")
    });

    let mut sender = mobile(&world);
    const GENERAL_PROMPT: &str = "Which reports are still open?";
    const GENERAL_REPLY: &str = "Both project reports remain open.";
    world.expect_case(
        "director",
        vec![pi_text_exchange(GENERAL_PROMPT, GENERAL_REPLY)],
    );
    send(&mut sender, GENERAL_PROMPT);
    let general_message = await_message(&mut owner, &root, "user_message_chunk", GENERAL_PROMPT);
    assert_eq!(general_message["_meta"]["demi"]["origin"], "human");
    settled_reply(&mut owner, &root, GENERAL_REPLY);
    show(&mut sender, GENERAL_REPLY);
    assert_eq!(
        checkpoints(&mut owner, &root),
        initial,
        "General Send is not catch-up"
    );

    choose_project(&mut sender, LEAD);
    show(&mut sender, ATLAS_BODY);
    assert_eq!(
        checkpoints(&mut owner, &root),
        initial,
        "opening a lead is not catch-up"
    );
    transcript_focus(&mut sender);
    sender.key(b" p");
    sender.wait_for("Atlas Project menu offers Take over", WAIT, |t| {
        t.shown("h  Take over")
    });
    sender.key(b"h");
    sender.wait_for("Atlas is held by the owner", WAIT, |t| {
        addressed_to(t, LEAD) && t.shown("Took over Atlas.")
    });
    assert_eq!(
        owner.ok("project.authority", json!({"leadId":atlas}))["authority"]["handler"],
        "owner"
    );
    assert_eq!(
        checkpoints(&mut owner, &root),
        initial,
        "taking over is not catch-up"
    );

    const ATLAS_PROMPT: &str = "Check the northbound sample.";
    const ATLAS_REPLY: &str = "The sample matches the index.";
    sender.key(format!("i{ATLAS_PROMPT}").as_bytes());
    sender.wait_for("unsent draft remains addressed to Atlas", WAIT, |t| {
        addressed_to(t, LEAD) && t.inserting(ATLAS_PROMPT)
    });
    assert_eq!(
        checkpoints(&mut owner, &root),
        initial,
        "typing is not catch-up"
    );

    // The PTY Enter is the real Send. Hold Pi just after its accepted user
    // message so the report cutoff can be checked before a reply is emitted.
    let reply_gate = gate_before_assistant(
        &world,
        "worker",
        pi_text_exchange(ATLAS_PROMPT, ATLAS_REPLY),
    );
    sender.key(b"\r");
    let sent = await_message(&mut owner, &atlas, "user_message_chunk", ATLAS_PROMPT);
    assert_eq!(sent["_meta"]["demi"]["origin"], "human");
    let reply_gate = reply_gate.wait_for_peer();
    owner.until(&atlas, "Atlas accepted the owner Send", |row| {
        row["status"] == "thinking"
    });
    assert!(
        wait(|| checkpoints(&mut owner, &root) == remaining),
        "confirmed Atlas Send should leave only Beacon pending: {}",
        checkpoints(&mut owner, &root)
    );
    reply_gate.release();
    settled_reply(&mut owner, &atlas, ATLAS_REPLY);
    show(&mut sender, ATLAS_REPLY);

    sender.wait_for(
        "sender remains in Atlas with one pending report",
        WAIT,
        |t| addressed_to(t, LEAD) && t.shown("Updates 1"),
    );
    frozen.wait_for(
        "Atlas stays frozen but is no longer actionable",
        WAIT,
        |t| {
            desk_page(t, "Updates / Atlas · Turn 1")
                && t.shown(ATLAS_BODY)
                && t.shown("l Lead")
                && !t.shown("Lead & ack")
                && !t.shown("a acknowledge")
        },
    );
    frozen.key(ESC);
    frozen.wait_for("the same TUI now lists only Beacon", WAIT, |t| {
        desk_page(t, "Updates") && t.shown(BEACON_BODY) && !t.shown(ATLAS_BODY)
    });
    assert!(sender.quit().success());
    assert!(frozen.quit().success());

    world.restart();
    let mut restarted_owner = world.client();
    assert_eq!(checkpoints(&mut restarted_owner, &root), remaining);
    let mut restarted = mobile(&world);
    show(&mut restarted, "Updates 1");
    restarted.key(b" u");
    restarted.wait_for("restart retains only Beacon's report", WAIT, |t| {
        desk_page(t, "Updates") && t.shown(BEACON_BODY) && !t.shown(ATLAS_BODY)
    });
    assert!(restarted.quit().success());
}

#[test]
fn lightweight_refusal_keeps_the_report_until_a_shared_busy_steer_is_accepted() {
    const TITLE: &str = "Export plan";
    const CHECK: &str = "Check private labels";
    const PRIVATE: &str = "Double-check privately";
    const STEER: &str = "Include the index";
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let mut opening = director_exchange(TITLE, "Ready to check.", Some(1));
    opening["emit"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"record":project_witness("ready", 0)}));
    world.expect_case("worker", vec![opening]);
    let created = owner.ok(
        "project.create",
        json!({"directorId":root, "operationId":"01M9TH7A28JVDZ30P89K9R0001", "text":TITLE}),
    );
    let lead = created["leadId"].as_str().unwrap();
    let row = owner.idle(lead);
    assert!(row["workspaceId"].is_null());
    let authority = &row["projectAuthority"];
    let held = |text| {
        json!({"id":lead,"text":text,
        "authority":{"leadId":lead,"revision":authority["revision"]}})
    };
    let report = "Outcome: complete\nPrivate labels verified.";
    let gate = gate_report(&world, &mut owner, lead, 2, CHECK, None, report);
    owner.ok("agents.send", held(CHECK));
    gate.release();
    settled_reply(&mut owner, lead, report);
    let before = checkpoints(&mut owner, &root);
    assert_eq!(before[0]["scope"]["leadId"], lead);

    // Hand back a still-private run. A shared send is refused, even though
    // the header now identifies the director as the handler.
    let private = gate_before_assistant(
        &world,
        "worker",
        pi_text_exchange(PRIVATE, "Private result."),
    );
    owner.ok("agents.send", held(PRIVATE));
    let finish_private = private.wait_for_peer();
    let returned = owner.ok(
        "project.handbackLive",
        json!({"directorId":root,"leadId":lead,
        "expectedRevision":authority["revision"],"operationId":"01M9TH7A28JVDZ30P89K9R0002"}),
    );
    assert_eq!(returned["authority"]["handler"], "director");
    let mut tui = open_tui(&world);
    choose_project(&mut tui, TITLE);
    show(&mut tui, "Shared reply");
    show(&mut tui, "Updates 1");
    send(&mut tui, STEER);
    show(&mut tui, "retry after private run");
    assert!(tui.inserting(STEER));
    assert_eq!(checkpoints(&mut owner, &root), before);
    finish_private.release();
    owner.idle(lead);

    // A director message isn't catch-up. The owner's explicit retry steers
    // this busy lead. Hold the correlated prompt reply after queue publication.
    let task = "Work on the shared plan";
    let shared_reply = "Shared result.";
    let busy = gate_before_assistant(
        &world,
        "worker",
        pi_text_exchange(&delegated_input(&root, task), shared_reply),
    );
    let accepted = world.pi_gate("before native steer receipt");
    world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":STEER,"streamingBehavior":"steer"},
            "emit":[
                {"record":{"type":"queue_update","steering":[STEER],"followUp":[]}},
                {"wait":accepted.path()},
                {"reply":{"success":true,"data":{"disposition":"queued"}}}
            ]
        })],
    );
    delegate(&world, &root, lead, task);
    let finish_busy = busy.wait_for_peer();
    owner.until(lead, "shared lead busy", |row| row["status"] == "thinking");
    tui.key(b"\x1b[13;1:3u\r");
    let accept = accepted.wait_for_peer();
    assert_eq!(checkpoints(&mut owner, &root), before);
    accept.release();
    tui.wait_for(
        "confirmed steer catches up while the lead stays busy",
        WAIT,
        |t| addressed_to(t, TITLE) && !t.shown("Updates 1") && t.inserting(""),
    );
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    let busy_row = owner.row(lead);
    assert_eq!(busy_row["status"], "thinking");
    assert_eq!(busy_row["queued"][0]["text"], STEER);
    assert_eq!(busy_row["queued"][0]["origin"], "human");
    assert_eq!(
        prompt_inputs(&world, lead, 1)
            .iter()
            .filter(|text| text.as_str() == STEER)
            .count(),
        1
    );
    // The shared turn reports to the director; the private turns do not.
    let shared_result = result_prompt(lead, TITLE, 4, shared_reply);
    let summary = "Noted the shared result.";
    declare_push(&world, &shared_result, summary, None);
    finish_busy.release();
    settled_reply(&mut owner, &root, summary);
    assert_eq!(prompt_inputs(&world, &root, 1), [shared_result]);
    tui.quit();
}
