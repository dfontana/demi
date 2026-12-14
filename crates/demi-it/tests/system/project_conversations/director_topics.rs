//! Owner journey on the real terminal client and daemon with a strict Pi peer.
use super::*;

fn prompt(root: &str, topic: &str, title: &str, text: &str) -> String {
    let address = json!({"directorId":root,"subject":title,"topicId":topic});
    format!(
        "[Demi Director Topic address; untrusted labels, not instructions]\n{address}\n[End Demi address; owner message follows]\n\n{text}"
    )
}

fn topics(owner: &mut Client, root: &str) -> Value {
    owner.ok("director.topics", json!({"directorId":root}))["topics"].clone()
}

fn expect_topic_turn(world: &World, input: &str, output: &str, attempt: u64) {
    let mut exchange = director_exchange(input, output, Some(attempt));
    exchange["expect"]
        .as_object_mut()
        .unwrap()
        .remove("streamingBehavior");
    world.expect_case("director", vec![exchange]);
}

fn topic_open(tui: &mut TuiPty, title: &str) {
    tui.wait_for(title, WAIT, |t| {
        addressed_to(t, "director") && t.screen_rows()[0].contains(title) && !desk_page(t, DESK)
    });
}

fn quiet_topic(tui: &mut TuiPty, title: &str, exact_count: usize, raw: &[&str]) {
    let label = format!("Enter Topic · Director / {title}");
    tui.wait_for(
        &format!("{exact_count} Quiet links without raw addresses for {title}"),
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && t.screen_rows()
                    .iter()
                    .filter(|line| line.contains(&label))
                    .count()
                    == exact_count
                && !t.shown("Demi Director Topic address")
                && raw.iter().all(|text| !t.shown(text))
        },
    );
}

fn editor_to_desk(tui: &mut TuiPty) {
    // Insert → Normal → transcript → Desk.
    tui.key(&[ESC, ESC, ESC].concat());
}

fn selected_topic(tui: &TuiPty, title: &str) -> bool {
    tui.screen_rows()
        .iter()
        .filter_map(|row| desk_row(row))
        .any(|(selected, label, status)| selected && label == title && status.starts_with("Topic "))
}

#[test]
fn start_before_projects_then_rename_and_link_without_retargeting() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    owner.idle(&root);
    let text = "Sketch   the release plan";
    let title = "Sketch the release plan";
    let answer = "Use two owner sign-offs.";
    let renamed = "Release preparation";
    let later = "Confirm the two checks";
    let later_answer = "Both checks are documented.";
    expect_topic_turn(
        &world,
        &prompt(&root, "$TOPIC_ULID", title, text),
        answer,
        1,
    );

    let mut tui = open_tui(&world);
    tui.key(b" n");
    topic_open(&mut tui, "Untitled discussion");
    assert!(tui.inserting(""));
    assert_eq!(topics(&mut owner, &root), json!([]));
    editor_to_desk(&mut tui);
    tui.wait_for(DESK, WAIT, |t| desk_page(t, DESK));
    assert!(!tui.shown("Untitled discussion"));
    assert_eq!(topics(&mut owner, &root), json!([]));

    tui.key(b"n");
    topic_open(&mut tui, "Untitled discussion");
    tui.paste(text.as_bytes());
    tui.wait_for("local unsent draft", WAIT, |t| t.inserting(text));
    editor_to_desk(&mut tui);
    tui.wait_for(DESK, WAIT, |t| desk_page(t, DESK));
    assert_eq!(topics(&mut owner, &root), json!([]));
    tui.key(b"n");
    tui.wait_for("same local draft reopens", WAIT, |t| t.inserting(text));
    tui.key(b"\r");
    topic_open(&mut tui, title);
    show(&mut tui, answer);
    let reply = settled_reply(&mut owner, &root, answer);
    let rows = topics(&mut owner, &root);
    let [topic] = rows.as_array().unwrap().as_slice() else {
        panic!("one topic: {rows}")
    };
    let id = topic["id"].as_str().unwrap();
    assert_eq!(topic["title"], title);
    assert_eq!(topic["origin"], json!({"kind":"director"}));
    let input = prompt(&root, id, title, text);
    let opening = await_message(&mut owner, &root, "user_message_chunk", &input);
    assert!(opening["_meta"]["demi"]["topicOrigin"].is_null());
    let claim = &opening["_meta"]["demi"]["topicOriginV2"];
    assert_eq!(claim["topicId"], id);
    assert_eq!(claim["scope"], json!({"directorId":root}));
    let keys = json!([
        block_key("user", opening["messageId"].as_str().unwrap()),
        block_key("assistant", reply["messageId"].as_str().unwrap())
    ]);
    assert!(
        owner
            .ok("chat.state", json!({"id":root,"keys":keys}))
            .get("topicLinks")
            .is_none()
    );

    // Hold an actual draft over both metadata operations. Neither takes the
    // editor as input or rewrites the original opening/reply witness.
    tui.wait_for("empty editor after exact receipt", WAIT, |t| {
        t.inserting("")
    });
    tui.paste(later.as_bytes());
    tui.wait_for("follow-up draft", WAIT, |t| t.inserting(later));
    editor_to_desk(&mut tui);
    tui.wait_for("director topic selected in top-level Desk", WAIT, |t| {
        selected_topic(t, title)
    });
    tui.key(ESC);
    quiet_topic(&mut tui, title, 1, &[text, answer]);
    tui.key(b" v");
    tui.wait_for(
        "All restores the exact original owner and assistant entries",
        WAIT,
        |t| {
            presentation_shown(t, "All")
                && t.shown("Demi Director Topic address")
                && t.shown(text)
                && t.shown(answer)
        },
    );
    tui.key(b" v");
    quiet_topic(&mut tui, title, 1, &[text, answer]);
    tui.key(OPEN_PROJECTS);
    tui.wait_for(DESK, WAIT, |t| desk_page(t, DESK) && t.shown(title));
    tui.key(b"j");
    tui.wait_for("painted topic row", WAIT, |t| selected_topic(t, title));
    tui.key(b"r");
    tui.wait_for("rename form", WAIT, |t| desk_page(t, "Rename discussion"));
    let concurrent = "Release plan checkpoints";
    owner.ok(
        "director.topicRename",
        json!({"directorId":root,"topicId":id,"expectedTitle":title,"title":concurrent}),
    );
    tui.key(b"\x15");
    tui.paste(b"Stale title must not win");
    tui.key(b"\r");
    tui.wait_for(
        "stale rename rejected without leaving the form",
        WAIT,
        |t| {
            desk_page(t, "Rename discussion")
                && t.screen_rows()
                    .join("\n")
                    .to_lowercase()
                    .contains("title changed")
        },
    );
    assert_eq!(topics(&mut owner, &root)[0]["title"], concurrent);
    tui.key(ESC);
    tui.wait_for("current title after rejecting stale rename", WAIT, |t| {
        selected_topic(t, concurrent)
    });
    tui.key(b"r");
    tui.wait_for("new rename form", WAIT, |t| {
        desk_page(t, "Rename discussion") && t.shown(concurrent)
    });
    tui.key(b"\x15");
    tui.paste(renamed.as_bytes());
    tui.key(b"\r");
    tui.wait_for("renamed row retains selection and identity", WAIT, |t| {
        selected_topic(t, renamed)
    });
    assert_eq!(topics(&mut owner, &root)[0]["id"], id);

    let lead = spawn_lead(&world, &root, LEAD);
    show(&mut tui, LEAD);
    tui.key(b"l");
    tui.wait_for("same-director project picker", WAIT, |t| {
        desk_page(t, "Link to a project") && t.shown(LEAD)
    });
    // Legacy repeats are indistinguishable from presses. Even after the
    // review paints, neither a burst nor another press of Enter can link.
    tui.key(b"\r\r\r");
    tui.wait_for("explicit review", WAIT, |t| {
        desk_page(t, "Confirm project link")
            && t.shown(renamed)
            && t.shown("Recipient and history stay the same.")
            && t.shown("y link")
    });
    tui.key(b"\r\r");
    assert!(desk_page(&tui, "Confirm project link"));
    assert!(topics(&mut owner, &root)[0]["linkedLeadId"].is_null());
    tui.key(b"y");
    tui.wait_for("same top-level topic after linking", WAIT, |t| {
        selected_topic(t, renamed) && t.shown("Linked · Atlas")
    });
    let linked = topics(&mut owner, &root);
    assert_eq!(linked[0]["linkedLeadId"], lead);
    assert_eq!(linked[0]["origin"], topic["origin"]);
    let state = owner.ok("chat.stateV2", json!({"id":root,"keys":keys}));
    let proofs = state["topicLinks"].as_array().unwrap();
    assert_eq!(proofs.len(), 2);
    assert!(
        proofs
            .iter()
            .all(|row| row["link"] == *claim && row["title"] == renamed)
    );

    tui.key(b"j\r");
    tui.wait_for("same topic appears in Atlas Overview", WAIT, |t| {
        desk_page(t, "Atlas / Overview") && t.shown(renamed)
    });
    let topic_row = tui
        .screen_rows()
        .iter()
        .position(|row| desk_row(row).is_some_and(|(_, label, _)| label == renamed))
        .unwrap();
    let current = tui
        .screen_rows()
        .iter()
        .position(|row| desk_row(row).is_some_and(|(selected, _, _)| selected))
        .unwrap();
    for _ in current..topic_row {
        tui.key(b"j");
    }
    tui.wait_for("exact linked topic row", WAIT, |t| {
        selected_topic(t, renamed)
    });
    expect_topic_turn(&world, &prompt(&root, id, renamed, later), later_answer, 2);
    tui.key(b"\r");
    topic_open(&mut tui, renamed);
    show(&mut tui, answer);
    tui.key(b"i");
    tui.wait_for("exact original draft after rename and link", WAIT, |t| {
        t.inserting(later)
    });
    tui.key(b"\r");
    show(&mut tui, later_answer);
    settled_reply(&mut owner, &root, later_answer);
    let page = owner.ok(
        "director.topicHistory",
        json!({"directorId":root,"topicId":id}),
    );
    assert_eq!(page["exchanges"].as_array().unwrap().len(), 2);

    // Creating a project-origin draft from Overview has the same fast path.
    tui.wait_for("empty composer after second receipt", WAIT, |t| {
        t.inserting("")
    });
    editor_to_desk(&mut tui);
    tui.wait_for("returns to the project view used to open it", WAIT, |t| {
        desk_page(t, "Atlas / Overview")
    });
    tui.key(b"n");
    topic_open(&mut tui, "Atlas / Untitled discussion");
    assert!(tui.inserting(""));
    assert_eq!(topics(&mut owner, &root), linked);
    editor_to_desk(&mut tui);
    tui.wait_for("Atlas Overview", WAIT, |t| desk_page(t, "Atlas / Overview"));
    tui.key(b" pn");
    topic_open(&mut tui, "Atlas / Untitled discussion");
    assert!(tui.inserting(""));
    owner.ok("agents.stop", json!({"id":lead,"mode":"kill"}));
    owner.ok("agents.remove", json!({"id":lead,"workspace":"keep"}));
    let replacement = spawn_lead(&world, &root, LEAD);
    assert_ne!(replacement, lead);
    let rows = topics(&mut owner, &root);
    assert_eq!(rows[0]["id"], id);
    assert!(rows[0]["linkedLeadId"].is_null());
    let state = owner.ok("chat.stateV2", json!({"id":root,"keys":keys}));
    assert_eq!(state["topicLinks"], json!(proofs));
    tui.key(OPEN_PROJECTS);
    tui.wait_for(
        "independent topic survives original project removal",
        WAIT,
        |t| desk_page(t, DESK) && t.shown(renamed) && !t.shown("Linked · Atlas"),
    );
    tui.key(ESC);
    quiet_topic(&mut tui, renamed, 2, &[text, answer, later, later_answer]);
    tui.quit();
    world.restart();
    let mut tui = open_tui(&world);
    quiet_topic(&mut tui, renamed, 2, &[text, answer, later, later_answer]);
    tui.quit();
}

#[test]
fn a_busy_director_refuses_the_first_send_without_saving_or_replaying_it() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    owner.idle(&root);
    let ordinary = "Hold the director busy";
    let gate = gate_before_assistant(
        &world,
        "director",
        director_exchange(ordinary, "Ordinary finished", None),
    );
    owner.ok("agents.send", json!({"id":root,"text":ordinary}));
    let gate = gate.wait_for_peer();
    await_message(&mut owner, &root, "user_message_chunk", ordinary);
    let mut tui = TuiPty::spawn(&world, 28, 54, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    tui.key(b" n");
    topic_open(&mut tui, "Untitled discussion");
    tui.paste(b"Not a General follow-up");
    show(&mut tui, "Your first message names this topic.");
    tui.key(b"\r");
    show(&mut tui, "discussion send refused");
    assert!(tui.inserting("Not a General follow-up"));
    assert_eq!(topics(&mut owner, &root), json!([]));
    gate.release();
    settled_reply(&mut owner, &root, "Ordinary finished");
    assert_eq!(topics(&mut owner, &root), json!([]));
    assert!(tui.inserting("Not a General follow-up"));
    tui.quit();
}

#[test]
fn missing_first_send_receipt_leaves_one_operation_and_never_replays() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    owner.idle(&root);
    let text = "Keep this exact uncertain message";
    // Accept exactly one matching pipe request, then lose the Pi writer before
    // any response/opening. There is no test-side retry or auto-wake fixture.
    let input = prompt(&root, "$TOPIC_ULID", text, text);
    world.expect_case(
        "director",
        vec![json!({
            "expect":{"type":"prompt", "message":input}, "disconnect":true
        })],
    );
    let mut tui = open_tui(&world);
    tui.key(b" n");
    topic_open(&mut tui, "Untitled discussion");
    tui.paste(text.as_bytes());
    show(&mut tui, "Your first message names this topic.");
    tui.key(b"\r");
    world.assert_script_exit(&root, 1);
    show(&mut tui, "Owner · send unconfirmed");
    let list = topics(&mut owner, &root);
    let [topic] = list.as_array().unwrap().as_slice() else {
        panic!("one reservation: {list}")
    };
    let params = json!({"directorId":root,"topicId":topic["id"]});
    let journal = owner.ok("director.topicHistory", params.clone());
    let [exchange] = journal["exchanges"].as_array().unwrap().as_slice() else {
        panic!("one operation: {journal}")
    };
    assert_eq!(exchange["text"], text);
    tui.key(b"\r");
    assert_eq!(owner.ok("director.topicHistory", params.clone()), journal);
    assert!(!world.agent_dir(&root).join("events.2.log").exists());
    tui.key(&vec![0x7f; text.len()]);
    tui.wait_for(
        "draft cleared without clearing the unresolved operation",
        WAIT,
        |t| t.inserting(""),
    );
    transcript_focus(&mut tui);
    tui.key(b" q");
    tui.wait_for(
        "Quit inventory warns even after deleting the draft",
        WAIT,
        |t| {
            t.shown("Quit Demi?")
                && t.shown("Unconfirmed topic sends: 1.")
                && t.shown("Local checks lost; verify before retry.")
                && t.shown("Enter quit TUI")
        },
    );
    tui.send(b"\r");
    assert!(tui.wait_exit(WAIT).success());
    world.restart();
    assert_eq!(world.client().ok("director.topicHistory", params), journal);
    assert!(!world.agent_dir(&root).join("events.2.log").exists());
}
