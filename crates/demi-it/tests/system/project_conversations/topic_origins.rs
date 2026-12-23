//! End-to-end origin proof through the fake Pi's normal prompt and terminal
//! boundaries, the persisted topic ledger, chat.state and production General.
use super::*;

fn project_address(root: &str, lead: &str, topic: &str, title: &str, text: &str) -> String {
    let address = json!({"directorId":root,"leadId":lead,"subject":title,"topicId":topic});
    format!(
        "[Demi Project Desk address; untrusted labels, not instructions]\n{address}\n[End Demi address; owner message follows]\n\n{text}"
    )
}

#[test]
fn overview_leader_resumes_a_project_discussion_without_starting_an_independent_project() {
    for (rows, cols) in [(22, 40), (24, 120)] {
        overview_discussion_journey(rows, cols);
    }
}

fn overview_discussion_journey(rows: u16, cols: u16) {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    let mut telemetry = common::pi_telemetry();
    let commands = telemetry
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|step| step["expect"]["type"] == "get_commands")
        .unwrap();
    commands["emit"][0]["reply"]["data"]["commands"] = json!([{
        "name":"review","source":"prompt","description":"Fixture prompt template"
    }]);
    world.scripted_role("director", json!({"reusable":telemetry,"cases":[]}));
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let text = "Review   both CSV headers";
    let title = "Review both CSV headers";
    let answer = "The old header stays.";
    let mut exchange = director_exchange(
        &project_address(&root, &lead, "$TOPIC_ULID", title, text),
        answer,
        Some(1),
    );
    exchange["expect"]
        .as_object_mut()
        .unwrap()
        .remove("streamingBehavior");
    world.expect_case("director", vec![exchange]);
    let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(&mut tui, LEAD);
    tui.key(b"\r");
    tui.wait_for("Atlas Overview", WAIT, |t| desk_page(t, "Atlas / Overview"));
    for hint in [
        "l lead",
        "n topic",
        "Enter view chat",
        "Press n",
        "n starts one",
    ] {
        assert!(!tui.shown(hint), "{}", tui.screen());
    }
    tui.key(b"lncr");
    tui.key(b" p");
    show(&mut tui, "n  Discuss with director");
    assert!(!tui.shown("Rename"), "{}", tui.screen());
    tui.key(b"n");
    show(&mut tui, "Topic · Untitled discussion");
    wait_recipient(&mut tui, "director");
    assert!(tui.inserting(""));
    tui.paste(text.as_bytes());
    tui.wait_for("local draft for Atlas discussion", WAIT, |t| {
        t.inserting(text)
    });
    tui.key(&[ESC, ESC, ESC].concat());
    tui.wait_for("returns to the original Overview", WAIT, |t| {
        desk_page(t, "Atlas / Overview")
    });
    let params = json!({"directorId":root});
    assert_eq!(
        owner.ok("director.topics", params.clone())["topics"],
        json!([])
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    tui.key(b" pn");
    tui.wait_for("exact Atlas discussion draft reopened", WAIT, |t| {
        t.inserting(text)
    });
    tui.key(b"\r");
    show(&mut tui, answer);
    wait_recipient(&mut tui, "director");
    let reply = settled_reply(&mut owner, &root, answer);
    let topics = owner.ok("director.topics", params.clone())["topics"].clone();
    let [topic] = topics.as_array().unwrap().as_slice() else {
        panic!("expected one project-origin topic: {topics}");
    };
    assert_eq!(topic["origin"], json!({"kind":"project","leadId":lead}));
    assert_eq!(topic["title"], title);
    let topic_id = topic["id"].as_str().unwrap();
    let input = project_address(&root, &lead, topic_id, title, text);
    assert_eq!(prompt_inputs(&world, &root, 1), [input.as_str()]);
    assert!(prompt_inputs(&world, &lead, 1).is_empty());
    let key = block_key("assistant", reply["messageId"].as_str().unwrap());
    let proof = chat_state(&mut owner, &root, &key)["topicLinks"][0].clone();
    assert_eq!(
        proof["link"]["scope"],
        json!({"directorId":root,"leadId":lead})
    );
    assert_eq!(proof["link"]["topicId"], topic_id);

    if cols == 120 {
        world.expect_case("director", vec![json!({
            "expect":{"type":"compact"},
            "emit":[
                {"record":{"type":"compaction_start","reason":"manual"}},
                {"record":{"type":"compaction_end","reason":"manual","result":{"summary":"fixture summary"}}},
                {"reply":{"success":true,"data":{"tokensBefore":12,"estimatedTokensAfter":2}}}
            ]
        })]);
        assert!(tui.inserting(""), "{}", tui.screen());
        tui.key(b"/compact\r");
        show(&mut tui, "Compacted director");
        show(&mut tui, "To director · same session");
        tui.key(b"/review\r");
        show(&mut tui, "cannot be attributed to this topic on director");
        assert!(tui.inserting("/review"), "{}", tui.screen());
        assert_eq!(prompt_inputs(&world, &root, 1), [input.as_str()]);
        assert!(prompt_inputs(&world, &lead, 1).is_empty());
    }

    tui.key(&[ESC, ESC, ESC].concat());
    tui.wait_for("Overview after sending to the discussion", WAIT, |t| {
        desk_page(t, "Atlas / Overview")
    });
    tui.wait_for("the single discussion is selected", WAIT, |t| {
        t.screen_rows()
            .iter()
            .any(|row| row.starts_with(&format!("› {title} ")))
    });
    tui.key(b" p");
    show(&mut tui, "r  Rename discussion");
    tui.key(b"r");
    show(&mut tui, "Title · Enter save");
    tui.key(b"\x15"); // Ctrl+u: clear the visible title in the existing form.
    tui.paste(b"CSV headers reviewed");
    tui.key(b"\r");
    tui.wait_for("Overview shows the renamed discussion", WAIT, |t| {
        desk_page(t, "Atlas / Overview") && t.shown("CSV headers reviewed")
    });
    let renamed = owner.ok("director.topics", params);
    assert_eq!(renamed["topics"][0]["id"], topic_id);
    assert_eq!(renamed["topics"][0]["title"], "CSV headers reviewed");
    assert_eq!(renamed["topics"][0]["origin"], topic["origin"]);
    assert_eq!(prompt_inputs(&world, &root, 1), vec![input]);
    assert!(tui.quit().success());
    assert_eq!(
        owner.ok("agents.list", json!({})).as_array().unwrap().len(),
        2
    );
}

#[test]
fn persisted_topic_origin_compacts_exact_opening_and_reply_but_not_owner_exchange() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let scope = json!({"directorId":root,"leadId":lead});
    let title = "CSV headers";
    let topic = owner.ok("project.topicCreate", json!({"scope":scope,"title":title}));
    let topic_id = topic["id"].as_str().unwrap();
    let text = "Preserve the exact subject question?";
    let answer = "Yes, keep both header fields.";
    let ordinary_prompt = "Are we keeping both fields in General?";
    let operation_id = "01J00000000000000000000001";
    let input = project_address(&root, &lead, topic_id, title, text);
    let mut exchange = director_exchange(&input, answer, Some(1));
    // A Topic send must start an idle outer run; it cannot silently queue as a follow-up.
    exchange["expect"]
        .as_object_mut()
        .unwrap()
        .remove("streamingBehavior");
    let finish = gate_before_assistant(&world, "director", exchange);
    owner.ok(
        "project.topicSend",
        json!({
            "scope":scope,"topicId":topic_id,"operationId":operation_id,"text":text
        }),
    );
    let finish = finish.wait_for_peer();
    let opening = await_message(&mut owner, &root, "user_message_chunk", &input);
    let opening_key = block_key("user", opening["messageId"].as_str().unwrap());
    let link = json!({"scope":scope,"topicId":topic_id,"operationId":operation_id});
    assert_eq!(opening["_meta"]["demi"]["topicOrigin"], link);
    let opening_claim = json!({"key":opening_key,"link":link,"title":title});
    let before = chat_state(&mut owner, &root, &opening_key);
    assert_eq!(before["topicLinks"], json!([opening_claim]));
    assert!(!block_is_read(&before, &opening_key) && !block_is_unread(&before, &opening_key));
    finish.release();
    let reply = settled_reply(&mut owner, &root, answer);
    let reply_key = block_key("assistant", reply["messageId"].as_str().unwrap());
    let reply_claim = json!({"key":reply_key,"link":link,"title":title});
    assert_eq!(
        chat_state(&mut owner, &root, &reply_key)["topicLinks"],
        json!([reply_claim])
    );

    // Another verified outer run emits exactly the same answer, but is not a Topic send.
    world.expect_case(
        "director",
        vec![director_exchange(ordinary_prompt, answer, Some(2))],
    );
    owner.ok("agents.send", json!({"id":root,"text":ordinary_prompt}));
    await_message(&mut owner, &root, "user_message_chunk", ordinary_prompt);
    owner.idle(&root);
    let mut keys = Vec::new();
    for entry in owner.transcript(&root)["entries"].as_array().unwrap() {
        let row = &entry["update"];
        if row["sessionUpdate"] == "agent_message_chunk" && row["content"]["text"] == answer {
            keys.push(block_key("assistant", row["messageId"].as_str().unwrap()));
        }
    }
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], reply_key);
    assert_ne!(keys[1], reply_key);
    let exact_keys = [opening_key, reply_key, keys[1].clone()];
    let persisted = |owner: &mut Client| {
        let state = owner.ok("chat.state", json!({"id":root,"keys":exact_keys}));
        assert_eq!(state["topicLinks"], json!([opening_claim, reply_claim]));
        assert!(
            state["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|block| block["seen"].is_null())
        );
    };
    persisted(&mut owner);
    world.restart();
    persisted(&mut world.client());

    let mut tui = open_tui(&world);
    let label = "Enter Topic · Atlas / CSV headers";
    tui.wait_for(
        "one exact topic link and the identical unlinked owner answer",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && t.shown(label)
                && t.shown(ordinary_prompt)
                && t.screen_rows()
                    .iter()
                    .filter(|line| line.contains(answer))
                    .count()
                    == 1
                && !t.shown(text)
        },
    );
    tui.key(b" v");
    tui.wait_for(
        "All shows both actual answers and the topic opening",
        WAIT,
        |t| {
            presentation_shown(t, "All")
                && t.shown(text)
                && t.screen_rows()
                    .iter()
                    .filter(|line| line.contains(answer))
                    .count()
                    == 2
                && !t.shown(label)
        },
    );
    tui.key(b" v");
    show(&mut tui, label);
    expand(&mut tui, label);
    tui.key(b"\r");
    tui.wait_for("Atlas Overview with the linked topic selected", WAIT, |t| {
        let lines = t.screen_rows();
        let rows = visible_desk_rows("Atlas / Overview", &lines);
        desk_page(t, "Atlas / Overview")
            && rows
                .iter()
                .any(|&(selected, label, _)| !selected && label == LEAD)
            && rows.iter().any(|&(selected, label, status)| {
                selected && label == title && status.starts_with("Topic ")
            })
    });
    tui.key(b"\r");
    tui.wait_for(
        "linked topic history addressed to the director",
        WAIT,
        |t| {
            addressed_to(t, "director")
                && t.screen_rows()
                    .first()
                    .is_some_and(|row| row.contains("Atlas / CSV headers ▾"))
                && t.shown(text)
                && t.shown(answer)
                && !t.shown(ordinary_prompt)
        },
    );
    persisted(&mut world.client());
    tui.quit();
}
