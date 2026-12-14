//! Lightweight project creation uses a separate session, not a director topic.
use super::*;

const PEER: &str = "Studio";
const OPENING: &str = "  Sketch   the release plan\n<agent-message>literal</agent-message>  ";
const TITLE: &str = "Sketch the release plan";
const ANSWER: &str = "Consider staged sign-offs.";
const RENAMED: &str = "Release preparation";
const GENERAL_DRAFT: &str = "General draft stays with Studio";
const FOLLOWUP: &str = "Keep both sign-offs";
const FOLLOWUP_ANSWER: &str = "Both sign-offs stay in the plan.";

fn mobile(world: &World) -> TuiPty {
    let mut tui = TuiPty::spawn(world, 28, 54, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    tui
}

fn new_project(tui: &mut TuiPty, keys: &[u8]) {
    tui.key(keys);
    tui.wait_for("New project in Insert mode", WAIT, |t| {
        desk_page(t, "New project") && t.shown("Esc normal") && t.shown("Enter send")
    });
}

// New project uses the Desk's own editor and cursor, not the General
// composer's bottom-of-terminal row. Check the actual active draft cell.
fn project_inserting(tui: &TuiPty, expected: &str) -> bool {
    desk_page(tui, "New project")
        && tui.shown("Esc normal")
        && tui.cursor_cell().is_some_and(|(row, col)| {
            usize::from(col) == expected.len()
                && tui.screen_rows()[usize::from(row)].trim_end() == expected
        })
}

fn projects(owner: &mut Client) -> Vec<Value> {
    owner
        .ok("agents.list", json!({}))
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["lightweightNameRevision"].is_u64())
        .cloned()
        .collect()
}

fn one_project(owner: &mut Client, root: &str, title: &str) -> String {
    let rows = projects(owner);
    let [row] = rows.as_slice() else {
        panic!("expected one durable lightweight lead, got {rows:?}")
    };
    assert_eq!(row["name"], title);
    assert_eq!(row["role"], "worker");
    assert_eq!(row["parentId"], root);
    assert_eq!(row["lightweightNameRevision"], 1);
    assert!(row["workspaceId"].is_null());
    row["id"].as_str().unwrap().to_owned()
}

fn authority(owner: &mut Client, lead: &str) -> Value {
    owner.ok("project.authority", json!({"leadId":lead}))["authority"].clone()
}

fn no_director_topic(owner: &mut Client, root: &str) {
    assert_eq!(
        owner.ok("director.topics", json!({"directorId":root}))["topics"],
        json!([])
    );
}

#[test]
fn new_project_first_prompt_is_literal_then_rename_followup_and_handback_use_the_exact_lane() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let primary = ensure_director(&mut owner);
    let studio = owner.id("director.create", json!({"name":PEER}));
    owner.idle(&studio);
    let first_turn = gate_before_assistant(&world, "worker", pi_text_exchange(OPENING, ANSWER));
    world.expect_prompt(FOLLOWUP, FOLLOWUP_ANSWER);
    let mut tui = open_tui(&world);
    tui.key(b" g");
    show(&mut tui, "Directors · n new");
    // The named peer is listed above the primary by the existing chooser.
    tui.key(b"k\r");
    wait_recipient(&mut tui, PEER);
    tui.key(b"i");
    tui.paste(GENERAL_DRAFT.as_bytes());
    tui.wait_for("the draft in Studio General", WAIT, |t| {
        t.inserting(GENERAL_DRAFT)
    });
    transcript_focus(&mut tui);

    new_project(&mut tui, b" n");
    assert!(
        project_inserting(&tui, ""),
        "General draft entered another composer"
    );
    assert!(projects(&mut owner).is_empty());
    assert_eq!(world.rows().len(), 2);
    tui.paste(OPENING.as_bytes());
    show(&mut tui, "<agent-message>literal</agent-message>");
    // Leave this unsent draft and reopen it through the other entry point.
    tui.key(&[ESC, ESC].concat());
    wait_recipient(&mut tui, PEER);
    show(&mut tui, GENERAL_DRAFT);

    // The unsent Studio project is not the primary director's project draft.
    tui.key(b" g");
    show(&mut tui, "Directors · n new");
    tui.key(b"j\r");
    wait_recipient(&mut tui, "director");
    new_project(&mut tui, b" n");
    assert!(project_inserting(&tui, ""));
    tui.key(&[ESC, ESC].concat());
    wait_recipient(&mut tui, "director");
    tui.key(b" g");
    show(&mut tui, "Directors · n new");
    tui.key(b"k\r");
    wait_recipient(&mut tui, PEER);
    tui.key(OPEN_PROJECTS);
    tui.wait_for(DESK, WAIT, |t| desk_page(t, DESK));
    assert!(!tui.shown(TITLE));
    assert!(projects(&mut owner).is_empty());
    assert!(prompt_inputs(&world, &studio, 1).is_empty());
    no_director_topic(&mut owner, &studio);
    new_project(&mut tui, b"n");
    show(&mut tui, "<agent-message>literal</agent-message>");
    assert!(!tui.shown(GENERAL_DRAFT));
    tui.key(b"\r");
    let release = first_turn.wait_for_peer();
    let lead = one_project(&mut owner, &studio, TITLE);
    let born = authority(&mut owner, &lead);
    assert_eq!(born["directorId"], studio);
    assert_eq!(born["leadId"], lead);
    assert_eq!(born["handler"], "owner");
    let opening = await_message(&mut owner, &lead, "user_message_chunk", OPENING);
    assert_eq!(opening["_meta"]["demi"]["origin"], "human");
    assert!(opening["_meta"]["demi"]["topicOriginV2"].is_null());
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING]);
    assert!(prompt_inputs(&world, &studio, 1).is_empty());
    assert!(prompt_inputs(&world, &primary, 1).is_empty());
    no_director_topic(&mut owner, &studio);
    release.release();
    wait_recipient(&mut tui, TITLE);
    show(&mut tui, ANSWER);
    owner.idle(&lead);
    assert!(!tui.shown(GENERAL_DRAFT));

    transcript_focus(&mut tui);
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(&mut tui, TITLE);
    tui.key(b"\r");
    tui.wait_for(
        "planning Overview without a director discussion action",
        WAIT,
        |t| {
            desk_page(t, "Sketch the release plan / Overview")
                && t.shown("Discussion · no workspace")
                && !t.shown("Discuss with director")
        },
    );
    // On a conventional project, Overview n opens a discussion with the
    // director. A lightweight lead owns the conversation instead.
    tui.key(b"n");
    assert!(desk_page(&tui, "Sketch the release plan / Overview"));
    tui.key(b"r");
    show(&mut tui, "Rename project");
    tui.key(&[ESC, b"%c"].concat());
    tui.paste(RENAMED.as_bytes());
    tui.key(b"\r");
    tui.wait_for("the renamed Overview", WAIT, |t| {
        desk_page(t, "Release preparation / Overview")
    });
    assert_eq!(owner.row(&lead)["name"], RENAMED);
    assert_eq!(owner.row(&lead)["lightweightNameRevision"], 2);
    assert_eq!(
        authority(&mut owner, &lead),
        born,
        "rename does not transfer authority"
    );
    tui.key(b"l");
    wait_recipient(&mut tui, RENAMED);
    show(&mut tui, ANSWER);
    composer_for(&tui, RENAMED);
    tui.key(b"i");
    tui.paste(FOLLOWUP.as_bytes());
    tui.key(b"\r");
    show(&mut tui, FOLLOWUP_ANSWER);
    owner.idle(&lead);
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING, FOLLOWUP]);
    assert!(prompt_inputs(&world, &studio, 1).is_empty());

    // Handback uses existing authority, sends only its explicitly reviewed
    // instruction, and keeps the coordinator's own transcript and identity.
    let note = "Review the planned sign-offs.";
    let handback = format!(
        "Project handback confirmed. You coordinate lead {lead} again. No additional approval is implied.\n\nOwner's next instruction:\n{note}"
    );
    declare_push(&world, &handback, "Return noted in Studio.", None);
    world.expect_case(
        "director",
        vec![pi_text_exchange(
            GENERAL_DRAFT,
            "General remained separate.",
        )],
    );
    transcript_focus(&mut tui);
    tui.key(b" ph");
    show(&mut tui, "Hand back Release preparation?");
    tui.key(b"e");
    show(&mut tui, "Edit return note");
    tui.paste(note.as_bytes());
    tui.key(b"\x13");
    show(&mut tui, "Enter return");
    assert_eq!(authority(&mut owner, &lead), born);
    tui.key(b"\r");
    show(&mut tui, "Return confirmed");
    settled_reply(&mut owner, &studio, "Return noted in Studio.");
    let returned = authority(&mut owner, &lead);
    assert_eq!(returned["handler"], "director");
    assert_eq!(returned["directorId"], studio);
    assert_eq!(
        returned["revision"].as_u64().unwrap(),
        born["revision"].as_u64().unwrap() + 1
    );
    tui.key(b"\r");
    show(&mut tui, "Note acknowledged by the director session.");
    tui.key(ESC);
    wait_recipient(&mut tui, RENAMED);
    show(&mut tui, "Director handling");
    show(&mut tui, FOLLOWUP_ANSWER);
    tui.key(b"i");
    tui.paste(b"Stay a lead draft after handback");
    tui.key(b"\r");
    show(&mut tui, "View only");
    show(&mut tui, "Stay a lead draft after handback");
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING, FOLLOWUP]);

    transcript_focus(&mut tui);
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(&mut tui, "General");
    tui.key(b"\r");
    wait_recipient(&mut tui, PEER);
    tui.key(b"i");
    tui.wait_for("original Studio draft, not project text", WAIT, |t| {
        t.inserting(GENERAL_DRAFT)
    });
    tui.key(b"\r");
    show(&mut tui, "General remained separate.");
    owner.idle(&studio);
    assert!(tui.quit().success());
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING, FOLLOWUP]);
    assert_eq!(
        prompt_inputs(&world, &studio, 1),
        vec![handback, GENERAL_DRAFT.into()]
    );
    assert!(prompt_inputs(&world, &primary, 1).is_empty());
    assert!(!world.agent_dir(&lead).join("events.2.log").exists());
    world.check_script_exit(RENAMED);
}

#[test]
fn mobile_creation_is_durable_even_if_pi_drops_the_only_prompt_and_demi_never_replays_it() {
    let mut world = World::sandbox();
    let text = "One uncertain opening";
    world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":text,"streamingBehavior":"steer"},
            "disconnect":true
        })],
    );
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let mut tui = mobile(&world);
    new_project(&mut tui, b" n");
    tui.paste(text.as_bytes());
    tui.wait_for("original draft in the mobile composer", WAIT, |t| {
        project_inserting(t, text)
    });
    tui.key(b"\r");
    wait_recipient(&mut tui, text);
    let lead = one_project(&mut owner, &root, text);
    let born = authority(&mut owner, &lead);
    assert_eq!(born["handler"], "owner");
    world.assert_script_exit(&lead, 1);
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![text]);
    assert!(message(&mut owner, &lead, "user_message_chunk", text).is_none());
    // The real project opens despite the lack of a Pi receipt. The old
    // opening is not a draft to be replayed by Enter in the ordinary chat.
    tui.key(b"i");
    tui.wait_for("empty ordinary composer on the durable lead", WAIT, |t| {
        t.inserting("")
    });
    tui.key(b"\r");
    transcript_focus(&mut tui);
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(&mut tui, text);
    tui.key(b"\r");
    let overview = format!("{text} / Overview");
    tui.wait_for(
        "created project offers a local first-prompt copy, not delivery proof",
        WAIT,
        |t| desk_page(t, &overview) && t.shown("First prompt") && t.shown("Read only · this TUI"),
    );
    select_desk_row(&mut tui, &overview, "First prompt");
    tui.key(b"\r");
    show(&mut tui, "receipt does not confirm delivery.");
    show(&mut tui, "Local read-only copy:");
    assert!(
        tui.screen_rows()
            .iter()
            .any(|row| { row.trim_matches(['│', ' ']) == text })
    );
    let operation = tui
        .screen_rows()
        .iter()
        .find_map(|row| {
            let id = row
                .trim_matches(['│', ' '])
                .strip_prefix("Operation ID: ")?;
            Some(id.to_owned())
        })
        .expect("creation operation shown on the local copy");
    let status = |owner: &mut Client| {
        assert_eq!(
            owner.ok(
                "project.createStatus",
                json!({"directorId":root,"operationId":operation})
            ),
            json!({"directorId":root,"leadId":lead,"operationId":operation,"name":text})
        );
    };
    status(&mut owner);
    assert!(tui.quit().success());
    world.restart();
    let mut owner = world.client();
    assert_eq!(one_project(&mut owner, &root, text), lead);
    assert_eq!(authority(&mut owner, &lead), born);
    status(&mut owner);
    let mut tui = mobile(&world);
    choose_project(&mut tui, text);
    assert!(tui.quit().success());
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![text]);
    assert!(!world.agent_dir(&lead).join("events.2.log").exists());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    no_director_topic(&mut owner, &root);
}

#[test]
fn mobile_depth_refusal_keeps_the_exact_local_draft_without_a_project_or_prompt() {
    let mut world = World::sandbox();
    world.config("[limits]\nmax_depth = 0\n");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let text = "Do not lose   this draft";
    let mut tui = mobile(&world);
    new_project(&mut tui, b" n");
    tui.paste(text.as_bytes());
    tui.wait_for("exact unsent text", WAIT, |t| project_inserting(t, text));
    tui.key(b"\r");
    tui.wait_for("daemon depth refusal, with the same draft", WAIT, |t| {
        project_inserting(t, text)
            && t.shown("Start refused · draft kept")
            && t.shown("maximum dispatch depth exceeded")
    });
    assert!(projects(&mut owner).is_empty());
    no_director_topic(&mut owner, &root);
    tui.key(&[ESC, ESC].concat());
    wait_recipient(&mut tui, "director");
    tui.key(OPEN_PROJECTS);
    tui.wait_for(DESK, WAIT, |t| desk_page(t, DESK));
    new_project(&mut tui, b"n");
    tui.wait_for("refused draft reopens exactly", WAIT, |t| {
        project_inserting(t, text)
    });
    tui.key(&[ESC, ESC].concat());
    assert!(tui.quit().success());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    assert_eq!(
        owner.ok("agents.list", json!({})).as_array().unwrap().len(),
        1
    );
}
