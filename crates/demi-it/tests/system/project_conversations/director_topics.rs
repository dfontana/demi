//! Pre-lightweight director-topic history remains visible but has no writer.
use rusqlite::{Connection, params};

use super::*;

const TOPIC_ID: &str = "01J00000000000000000000001";
const OPERATION_ID: &str = "01J00000000000000000000002";
const TITLE: &str = "Release preparation";
const TEXT: &str = "Sketch   the release plan";
const ANSWER: &str = "Use two owner sign-offs.";

fn historical_address(root: &str) -> String {
    let address = json!({"directorId":root,"subject":TITLE,"topicId":TOPIC_ID});
    format!(
        "[Demi Director Topic address; untrusted labels, not instructions]\n{address}\n[End Demi address; owner message follows]\n\n{TEXT}"
    )
}

fn historical_link(root: &str) -> Value {
    json!({"scope":{"directorId":root},"topicId":TOPIC_ID,"operationId":OPERATION_ID})
}

fn seed_historical_topic(world: &mut World, owner: &mut Client, root: &str) -> [Value; 2] {
    // Capture real Pi boundaries for a turn using the old address. Once the
    // fixture's daemon is stopped, add the old outgoing topic metadata and
    // its ledger. Replay still has to prove the exact opening and settlement.
    let input = historical_address(root);
    world.expect_case("director", vec![director_exchange(&input, ANSWER, Some(1))]);
    let mut feed = world.client();
    feed.ok("events.subscribe", json!({"ids":[root]}));
    owner.ok("agents.send", json!({"id":root,"text":input}));
    let opening = (0..50)
        .find_map(|_| {
            let event = feed.note().expect("opening event from the real daemon");
            let p = &event["params"];
            let data = &p["event"]["data"];
            (event["method"] == "event"
                && p["agentId"] == root
                && data["sessionUpdate"] == "user_message_chunk"
                && data["content"]["text"] == input)
                .then(|| {
                    (
                        data["messageId"].as_str().unwrap().to_owned(),
                        p["cursor"].clone(),
                    )
                })
        })
        .expect("exact opening on the feed");
    let reply = settled_reply(owner, root, ANSWER);
    let reply_id = reply["messageId"].as_str().unwrap();
    world.stop_daemon();
    let archive = world.agent_dir(root).join("events.1.log");
    let mut recorded = String::new();
    let mut amended = 0;
    for line in std::fs::read_to_string(&archive).unwrap().lines() {
        let fields = line.splitn(4, '\t').collect::<Vec<_>>();
        if let [seq, "i", at, raw] = fields.as_slice() {
            let mut frame: Value = serde_json::from_str(raw).unwrap();
            if frame["type"] == "prompt" && frame["message"] == input {
                frame.as_object_mut().unwrap().remove("streamingBehavior");
                frame["_meta"]["demi"]["topicOriginV2"] = historical_link(root);
                recorded.push_str(&format!("{seq}\ti\t{at}\t{frame}\n"));
                amended += 1;
                continue;
            }
        }
        recorded.push_str(line);
        recorded.push('\n');
    }
    assert_eq!(amended, 1, "one legacy prompt in the fixture archive");
    std::fs::write(archive, recorded).unwrap();
    {
        let mut db = Connection::open_with_flags(
            world.path("home/state/demi/demi.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        let tx = db.transaction().unwrap();
        tx.execute(
            "INSERT INTO director_topics(id,director_id,title,auto_title) VALUES(?1,?2,?3,0)",
            params![TOPIC_ID, root, TITLE],
        )
        .unwrap();
        let state = json!({"kind":"accepted","disposition":"sent"});
        assert_eq!(
            tx.execute(
                "INSERT INTO director_topic_submissions(operation_id,topic_id,text,submitted_at,state,
                     session,launch,address_title,opening_id,opening_cursor,reply_id)
                 SELECT ?1,?2,?3,1,?4,a.session_ref,r.launch_n,?5,?6,?7,r.id
                 FROM agents a JOIN turn_results r ON r.worker_id=a.id
                 WHERE a.id=?8 AND r.source_message_id=?9",
                params![OPERATION_ID, TOPIC_ID, TEXT, state.to_string(), TITLE,
                    opening.0, opening.1.to_string(), root, reply_id],
            )
            .unwrap(),
            1,
            "the ledger points to the exact historical assistant settlement"
        );
        tx.commit().unwrap();
    }
    world.start_daemon(&[]);
    [
        block_key("user", &opening.0),
        block_key("assistant", reply_id),
    ]
}

#[test]
fn retired_director_topic_links_to_exact_read_only_history_after_restart() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let keys = seed_historical_topic(&mut world, &mut owner, &root);
    let mut owner = world.client();
    let director_params = json!({"directorId":root});
    let history_params = json!({"directorId":root,"topicId":TOPIC_ID});
    let topics = owner.ok("director.topics", director_params.clone())["topics"].clone();
    assert_eq!(topics.as_array().unwrap().len(), 1);
    assert_eq!(topics[0]["id"], TOPIC_ID);
    assert_eq!(topics[0]["origin"], json!({"kind":"director"}));
    assert!(topics[0]["linkedLeadId"].is_null());
    let history = owner.ok("director.topicHistory", history_params.clone());
    let [exchange] = history["exchanges"].as_array().unwrap().as_slice() else {
        panic!("expected the one historical exchange: {history}")
    };
    assert_eq!(exchange["opening"]["messageId"], keys[0]["id"]);
    assert_eq!(exchange["reply"]["source"]["messageId"], keys[1]["id"]);
    assert_eq!(exchange["text"], TEXT);
    assert_eq!(exchange["reply"]["text"], ANSWER);
    let proof = historical_link(&root);
    let query = json!({"id":root,"keys":keys});
    assert!(
        owner
            .ok("chat.state", query.clone())
            .get("topicLinks")
            .is_none()
    );
    assert_eq!(
        owner.ok("chat.stateV2", query)["topicLinks"],
        json!([
            {"key":keys[0], "link":proof, "title":TITLE},
            {"key":keys[1], "link":proof, "title":TITLE}
        ])
    );

    let mut tui = open_tui(&world);
    let label = format!("Enter Topic · Director / {TITLE}");
    tui.wait_for(
        "only the verified historical topic link in Quiet",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && t.screen_rows()
                    .iter()
                    .filter(|row| row.contains(&label))
                    .count()
                    == 1
                && !t.shown("Demi Director Topic address")
                && !t.shown(TEXT)
                && !t.shown(ANSWER)
        },
    );
    tui.key(b" v");
    tui.wait_for("All restores the original entries", WAIT, |t| {
        presentation_shown(t, "All")
            && t.shown("Demi Director Topic address")
            && t.shown(TEXT)
            && t.shown(ANSWER)
            && !t.shown(&label)
    });
    tui.key(b" v");
    show(&mut tui, &label);
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(&mut tui, TITLE);
    assert!(!tui.shown("r rename"));
    assert!(!tui.shown("l link"));
    tui.key(b"rl");
    assert!(desk_page(&tui, DESK));
    tui.key(ESC);
    show(&mut tui, &label);
    expand(&mut tui, &label);
    tui.key(b"\r");
    tui.wait_for("historical exchange opens read-only", WAIT, |t| {
        t.screen_rows()[0].contains(TITLE)
            && t.shown("Read only")
            && t.shown(TEXT)
            && t.shown(ANSWER)
            && !t.shown("Demi Director Topic address")
            && !t.inserting("")
    });
    tui.key(b"i");
    tui.paste(b"Must not route to the director");
    tui.key(b"\r");
    assert!(!tui.shown("Must not route to the director"));
    assert!(tui.quit().success());

    assert_eq!(owner.ok("director.topicHistory", history_params), history);
    assert_eq!(
        owner.ok("director.topics", director_params)["topics"],
        topics
    );
    assert_eq!(
        prompt_inputs(&world, &root, 1),
        vec![historical_address(&root)]
    );
    assert!(!world.agent_dir(&root).join("events.2.log").exists());
}
