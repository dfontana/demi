//! A disposable pre-retirement store, exercised through current General.
use rusqlite::{Connection, params};

use super::*;

const TOPIC_ID: &str = "01J00000000000000000000001";
const OPERATION_ID: &str = "01J00000000000000000000002";
const TITLE: &str = "Release preparation";
const TEXT: &str = "Sketch the old release plan";
const ANSWER: &str = "Use two owner sign-offs.";
const ORDINARY: &str = "What do we do in General?";
const DRAFT: &str = "Unsent General note";

struct HistoricalTurn {
    input: String,
    keys: [Value; 3],
}

fn seed_old_store(
    world: &mut World,
    owner: &mut Client,
    root: &str,
    lead: Option<&str>,
) -> HistoricalTurn {
    let mut address = json!({"directorId":root,"subject":TITLE,"topicId":TOPIC_ID});
    let mut scope = json!({"directorId":root});
    let tag = if let Some(lead) = lead {
        address["leadId"] = json!(lead);
        scope["leadId"] = json!(lead);
        "Demi Project Desk address"
    } else {
        "Demi Director Topic address"
    };
    let input = format!(
        "[{tag}; untrusted labels, not instructions]\n{address}\n[End Demi address; owner message follows]\n\n{TEXT}"
    );
    let link = json!({"scope":scope,"topicId":TOPIC_ID,"operationId":OPERATION_ID});

    // Record real protocol/session boundaries using strict scripted Pi. While
    // stopped, add exactly the outgoing metadata and ledger rows a prior
    // daemon would have written. No current Topic RPC is used to make proof.
    world.expect_case("director", vec![director_exchange(&input, ANSWER, Some(1))]);
    let mut feed = world.client();
    feed.ok("events.subscribe", json!({"ids":[root]}));
    owner.ok("agents.send", json!({"id":root,"text":input}));
    let (opening_id, cursor) = (0..50)
        .find_map(|_| {
            let event = feed.note().expect("recorded opening event");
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

    // Exact same assistant bytes on an ordinary turn must not be suppressed.
    world.expect_case(
        "director",
        vec![director_exchange(ORDINARY, ANSWER, Some(2))],
    );
    owner.ok("agents.send", json!({"id":root,"text":ORDINARY}));
    owner.until(root, "ordinary turn settled", |r| {
        r["conversation"]["turn"] == 2
    });
    owner.idle(root);
    let page = owner.transcript(root);
    let replies: Vec<_> = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| {
            let row = &entry["update"];
            (row["sessionUpdate"] == "agent_message_chunk" && row["content"]["text"] == ANSWER)
                .then(|| row["messageId"].as_str().unwrap())
        })
        .collect();
    let [first, ordinary] = replies.as_slice() else {
        panic!("expected two exact replies: {page}")
    };
    assert_eq!(*first, reply_id);
    assert_ne!(*ordinary, reply_id);
    let keys = [
        block_key("user", &opening_id),
        block_key("assistant", reply_id),
        block_key("assistant", ordinary),
    ];
    assert!(
        owner
            .ok("chat.state", json!({"id":root,"keys":keys}))
            .get("historicalTopicBlocks")
            .is_none()
    );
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
                let field = if lead.is_some() {
                    "topicOrigin"
                } else {
                    "topicOriginV2"
                };
                frame["_meta"]["demi"][field] = link.clone();
                recorded.push_str(&format!("{seq}\ti\t{at}\t{frame}\n"));
                amended += 1;
                continue;
            }
        }
        recorded.push_str(line);
        recorded.push('\n');
    }
    assert_eq!(amended, 1);
    std::fs::write(archive, recorded).unwrap();

    let mut db = Connection::open_with_flags(
        world.path("home/state/demi/demi.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    let tx = db.transaction().unwrap();
    let (ledger, title_column, title_value) = if let Some(lead) = lead {
        tx.execute(
            "INSERT INTO project_topics(id,director_id,lead_id,title) VALUES(?1,?2,?3,?4)",
            params![TOPIC_ID, root, lead, TITLE],
        )
        .unwrap();
        ("topic_submissions", "", "")
    } else {
        tx.execute(
            "INSERT INTO director_topics(id,director_id,title,auto_title) VALUES(?1,?2,?3,0)",
            params![TOPIC_ID, root, TITLE],
        )
        .unwrap();
        ("director_topic_submissions", ",address_title", ",?9")
    };
    let state = json!({"kind":"accepted","disposition":"sent"}).to_string();
    let cursor = cursor.to_string();
    let sql = format!(
        "INSERT INTO {ledger}(operation_id,topic_id,text,submitted_at,state,session,launch,
             opening_id,opening_cursor,reply_id{title_column})
         SELECT ?1,?2,?3,1,?4,a.session_ref,r.launch_n,?5,?6,r.id{title_value}
           FROM agents a JOIN turn_results r ON r.worker_id=a.id
          WHERE a.id=?7 AND r.source_message_id=?8 AND r.launch_n=1"
    );
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![
        &OPERATION_ID,
        &TOPIC_ID,
        &TEXT,
        &state,
        &opening_id,
        &cursor,
        &root,
        &reply_id,
    ];
    if lead.is_none() {
        args.push(&TITLE);
    }
    assert_eq!(
        tx.execute(&sql, args.as_slice()).unwrap(),
        1,
        "exact historical settlement"
    );
    tx.commit().unwrap();
    drop(db);
    world.start_daemon(&[]);
    HistoricalTurn { input, keys }
}

fn history_journey(project_origin: bool) {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let origin_lead = project_origin.then_some(lead.as_str());
    let HistoricalTurn { input, keys } = seed_old_store(&mut world, &mut owner, &root, origin_lead);
    let mut owner = world.client();
    let state = |owner: &mut Client| owner.ok("chat.state", json!({"id":root,"keys":keys}));
    let expected: Vec<_> = keys[..2]
        .iter()
        .map(|key| {
            let mut proof = json!({"key":key,"directorId":root,"operationId":OPERATION_ID});
            if let Some(lead) = origin_lead {
                proof["leadId"] = json!(lead);
            }
            proof
        })
        .collect();
    let assert_history_state = |owner: &mut Client| {
        let state = state(owner);
        assert_eq!(state["allActivity"], false, "{state}");
        assert_eq!(state["historicalTopicBlocks"], json!(expected), "{state}");
        assert!(state.get("topicLinks").is_none());
        assert!(
            state["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|block| block["seen"].is_null())
        );
    };
    assert_history_state(&mut owner);
    let tag = if project_origin {
        "Demi Project Desk address"
    } else {
        "Demi Director Topic address"
    };
    let answer_count = |t: &TuiPty| {
        t.screen_rows()
            .iter()
            .filter(|row| row.contains(ANSWER))
            .count()
    };
    let quiet = |t: &TuiPty| {
        presentation_shown(t, "Quiet")
            && t.shown(ORDINARY)
            && answer_count(t) == 1
            && !t.shown(TEXT)
            && !t.shown(tag)
            && !t.shown(TITLE)
            && !t.shown("Enter Topic")
    };
    let all = |t: &TuiPty| {
        presentation_shown(t, "All")
            && t.shown(ORDINARY)
            && answer_count(t) == 2
            && t.shown(TEXT)
            && !t.shown("Enter Topic")
    };
    for (rows, cols) in [(24, 120), (28, 54), (22, 40)] {
        let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
        tui.wait_for("Quiet keeps only the ordinary exchange", WAIT, quiet);
        composer_for(&tui, "director");
        tui.key(b" v");
        tui.wait_for(
            "All shows both exact replies and the old opening",
            WAIT,
            all,
        );
        // On a tight viewport the raw address header can be above the tail.
        if cols >= 54 {
            assert!(tui.shown(tag), "{}", tui.screen());
        }
        composer_for(&tui, "director");
        tui.key(b" v");
        tui.wait_for("back in Quiet", WAIT, quiet);

        tui.key(b"i");
        tui.paste(DRAFT.as_bytes());
        tui.wait_for("unchanged General recipient and composer", WAIT, |t| {
            t.inserting(DRAFT)
        });
        transcript_focus(&mut tui);
        tui.key(OPEN_PROJECTS);
        select_project_desk_row(&mut tui, LEAD);
        assert!(!tui.shown(TITLE), "{}", tui.screen());
        tui.key(b"\r");
        tui.wait_for("Atlas Overview with no discussion row", WAIT, |t| {
            desk_page(t, "Atlas / Overview")
        });
        assert!(!tui.shown(TITLE), "{}", tui.screen());
        tui.key(b" p");
        show(&mut tui, "Space p · Project");
        assert!(!tui.shown("Discuss with director"), "{}", tui.screen());
        tui.key(ESC);
        tui.wait_for("dismiss Project menu", WAIT, |t| {
            desk_page(t, "Atlas / Overview") && !t.shown("Space p · Project")
        });
        tui.key(ESC);
        tui.wait_for("return to Project Desk", WAIT, |t| desk_page(t, DESK));
        tui.key(ESC);
        tui.wait_for("Quiet General keeps its unsent draft", WAIT, |t| {
            quiet(t) && t.shown(DRAFT)
        });
        assert!(tui.quit().success());
    }
    assert_history_state(&mut owner);
    assert_eq!(prompt_inputs(&world, &root, 1), [input.as_str(), ORDINARY]);
    assert!(!world.agent_dir(&root).join("events.2.log").exists());
}

#[test]
fn old_project_origin_is_quiet_only_without_a_navigation_target() {
    history_journey(true);
}

#[test]
fn old_director_origin_is_quiet_only_without_a_navigation_target() {
    history_journey(false);
}
