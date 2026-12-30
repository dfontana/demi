//! New project starts the lead's own session without sending to General.
use super::*;

const PEER: &str = "Studio";
const OPENING: &str = "  Sketch   the release plan\n<agent-message>literal</agent-message>  ";
const TITLE: &str = "Sketch the release plan";
const ANSWER: &str = "Consider staged sign-offs.";
const RENAMED: &str = "Release preparation";
const GENERAL_DRAFT: &str = "General draft stays with Studio";
const LEAD_DRAFT: &str = "Stay a lead draft through both handler changes";
const FOLLOWUP: &str = "Keep both sign-offs";
const FOLLOWUP_ANSWER: &str = "Both sign-offs stay in the plan.";
const ENTER_RELEASE: &[u8] = b"\x1b[13;1:3u";

fn composer_row_shows(tui: &TuiPty, text: &str) -> bool {
    tui.cursor_cell().is_some_and(|(row, _)| {
        tui.screen_rows()
            .get(usize::from(row))
            .is_some_and(|line| line.contains(text))
    })
}

fn mobile(world: &World) -> TuiPty {
    let mut tui = TuiPty::spawn(world, 28, 54, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    tui
}

fn new_project(tui: &mut TuiPty, keys: &[u8]) {
    tui.key(keys);
    tui.wait_for("New project with bottom composer in Insert", WAIT, |t| {
        desk_page(t, "New project") && t.shown("Enter send") && t.shown("INSERT")
    });
}

// Read the actual active editor cell, not a suggestion or transcript echo.
fn project_inserting(tui: &TuiPty, expected_line: &str) -> bool {
    use unicode_width::UnicodeWidthStr;

    desk_page(tui, "New project")
        && tui.shown("INSERT")
        && tui.cursor_cell().is_some_and(|(row, col)| {
            usize::from(col) == expected_line.width()
                && tui.screen_rows()[usize::from(row)].trim_end() == expected_line.trim_end()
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

#[test]
fn new_project_first_prompt_is_literal_then_rename_followup_and_toggle_keep_the_exact_lane() {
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
    assert!(opening["_meta"]["demi"]["topicOrigin"].is_null());
    assert!(opening["_meta"]["demi"]["topicOriginV2"].is_null());
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING]);
    assert!(prompt_inputs(&world, &studio, 1).is_empty());
    assert!(prompt_inputs(&world, &primary, 1).is_empty());
    release.release();
    wait_recipient(&mut tui, TITLE);
    show(&mut tui, ANSWER);
    owner.idle(&lead);
    assert!(!tui.shown(GENERAL_DRAFT));

    transcript_focus(&mut tui);
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(&mut tui, TITLE);
    tui.key(b"\r");
    tui.wait_for("workspace-free Overview", WAIT, |t| {
        desk_page(t, "Sketch the release plan / Overview") && t.shown("No workspace")
    });
    // Its Overview uses the Project menu, with no bare rename action.
    for hint in ["r rename", "l lead", "Enter view chat", "Space p h"] {
        assert!(!tui.shown(hint), "{}", tui.screen());
    }
    tui.key(b"lncr");
    tui.key(b" p");
    show(&mut tui, "r  Rename project");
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
    tui.key(b" pl");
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

    // Transfer from the renamed lead chat without submitting either chat's
    // draft or adding a message. Check the two painted directions separately.
    transcript_focus(&mut tui);
    tui.key(b"i");
    tui.paste(LEAD_DRAFT.as_bytes());
    tui.wait_for("unsent lead draft", WAIT, |t| t.inserting(LEAD_DRAFT));
    transcript_focus(&mut tui);
    tui.key(b" p");
    show(&mut tui, "h  Hand back");
    assert_eq!(authority(&mut owner, &lead), born);
    tui.key(b"h");
    show(&mut tui, "Handed back Release preparation.");
    let returned = authority(&mut owner, &lead);
    assert_eq!(returned["handler"], "director");
    assert_eq!(returned["directorId"], studio);
    assert_eq!(
        returned["revision"].as_u64().unwrap(),
        born["revision"].as_u64().unwrap() + 1
    );
    assert!(addressed_to(&tui, RENAMED));
    show(&mut tui, "Director handling");
    show(&mut tui, FOLLOWUP_ANSWER);
    tui.key(b"i");
    tui.wait_for("same lead draft after handback", WAIT, |t| {
        t.inserting(LEAD_DRAFT)
    });
    // Enter would now be a shared steer. Inspect the warning but keep
    // this private draft unsent across the second change of handler.
    show(&mut tui, "Shared reply");
    show(&mut tui, LEAD_DRAFT);
    transcript_focus(&mut tui);
    tui.key(b" p");
    show(&mut tui, "h  Take over");
    tui.key(b"h");
    show(&mut tui, "Took over Release preparation.");
    assert!(addressed_to(&tui, RENAMED));
    let back = authority(&mut owner, &lead);
    assert_eq!(back["handler"], "owner");
    assert_eq!(back["leadId"], lead);
    assert_eq!(back["directorId"], studio);
    assert_eq!(
        back["revision"].as_u64().unwrap(),
        returned["revision"].as_u64().unwrap() + 1
    );
    tui.key(b"i");
    tui.wait_for("same lead draft after take over", WAIT, |t| {
        t.inserting(LEAD_DRAFT)
    });
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING, FOLLOWUP]);
    assert!(prompt_inputs(&world, &studio, 1).is_empty());

    world.expect_case(
        "director",
        vec![pi_text_exchange(
            GENERAL_DRAFT,
            "General remained separate.",
        )],
    );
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
    assert_eq!(prompt_inputs(&world, &studio, 1), vec![GENERAL_DRAFT]);
    assert!(prompt_inputs(&world, &primary, 1).is_empty());
    assert!(!world.agent_dir(&lead).join("events.2.log").exists());
    world.check_script_exit(RENAMED);
}

#[test]
fn delete_owner_held_discussion_without_handing_back_or_prompting_general() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let mut director = world.agent_client(&root);
    world.expect_prompt("Quiet sketch", "Private draft ready.");
    let mut tui = mobile(&world);
    tui.key(b"i");
    tui.paste(GENERAL_DRAFT.as_bytes());
    show(&mut tui, GENERAL_DRAFT);
    transcript_focus(&mut tui);
    new_project(&mut tui, b" n");
    tui.paste(b"Quiet sketch");
    tui.key(b"\r");
    wait_recipient(&mut tui, "Quiet sketch");
    show(&mut tui, "Private draft ready.");
    let lead = one_project(&mut owner, &root, "Quiet sketch");
    owner.idle(&lead);
    let held = authority(&mut owner, &lead);
    assert_eq!(held["handler"], "owner");
    transcript_focus(&mut tui);
    tui.key(b"i");
    tui.paste(b"Unsent private sketch");
    show(&mut tui, "Unsent private sketch");
    transcript_focus(&mut tui);
    world.ok(&["agent", "stop", &lead]);
    show(&mut tui, "parked");
    show(&mut tui, "You handling");
    tui.key(b" ad");
    show(&mut tui, "Delete agent?");
    show(&mut tui, &lead);
    show(&mut tui, "Enter/k");
    show(&mut tui, "No Demi workspace");
    show(&mut tui, "Discard local drafts");
    tui.key(ESC);
    wait_recipient(&mut tui, "Quiet sketch");
    show(&mut tui, "Unsent private sketch");
    assert_eq!(authority(&mut owner, &lead), held);
    assert!(director.request("agents.get", json!({"id":lead})).is_err());
    assert_eq!(prompt_inputs(&world, &lead, 1), ["Quiet sketch"]);

    tui.key(b" ad");
    show(&mut tui, "Enter/k");
    tui.key(b"\r");
    show(&mut tui, "Deleted Quiet sketch.");
    show(&mut tui, "No Demi workspace.");
    tui.key(ESC);
    wait_recipient(&mut tui, "director");
    tui.key(OPEN_PROJECTS);
    tui.wait_for(DESK, WAIT, |t| desk_page(t, DESK));
    assert!(tui.shown("General"));
    assert!(!tui.shown("Quiet sketch"));
    assert!(projects(&mut owner).is_empty());
    assert!(authority(&mut owner, &lead).is_null());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    tui.key(ESC);
    show(&mut tui, GENERAL_DRAFT);
    assert!(!tui.shown("Unsent private sketch"));
    tui.key(b" q");
    show(&mut tui, "q quit TUI");
    assert!(
        tui.shown("Unsaved drafts (1): director"),
        "{}",
        tui.screen()
    );
    tui.key(b"q");
    assert!(tui.wait_exit(WAIT).success());
    world.restart();
    assert!(projects(&mut world.client()).is_empty());
    assert!(authority(&mut world.client(), &lead).is_null());
}

#[test]
fn director_general_shows_real_workspace_free_lead_message_after_handback() {
    use demi_protocol::{envelope::format_agent_message, ids::AgentId};

    const LEAD: &str = "Export plan";
    const BODY: &str = "Choose an export format.";
    const REPLY: &str = "Use CSV for this release.";
    for (rows, cols) in [(24, 120), (28, 54)] {
        let mut world = World::sandbox();
        // Even launching inside a repository doesn't select it for a new
        // project. This is deliberately the same directory as the TUI's cwd.
        world.jj(&world.path("work"), &["git", "init", "--colocate"]);
        world.expect_prompt(LEAD, "The export plan is ready to discuss.");
        world.start_daemon(&[]);
        let mut owner = world.client();
        let director = ensure_director(&mut owner);
        let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
        wait_recipient(&mut tui, "director");
        new_project(&mut tui, b" n");
        show(&mut tui, "Repository · none");
        tui.paste(LEAD.as_bytes());
        tui.key(b"\r");
        wait_recipient(&mut tui, LEAD);
        show(&mut tui, "The export plan is ready to discuss.");
        let lead = one_project(&mut owner, &director, LEAD);
        let row = owner.idle(&lead);
        assert!(row["projectRepository"].is_null());
        let cwd = std::path::Path::new(row["cwd"].as_str().unwrap());
        assert!(cwd.is_dir() && !cwd.ancestors().any(|dir| dir.join(".jj").exists()));
        assert_eq!(
            common::sql(&world, "SELECT COUNT(*) FROM workspaces"),
            json!([[0]])
        );

        let send = json!({"id":director,"text":BODY});
        let mut bridge = world.agent_client(&lead);
        let blocked = bridge.request("agents.send", send.clone()).unwrap_err();
        assert_eq!(blocked["noEffect"], "refused");
        assert!(prompt_inputs(&world, &director, 1).is_empty());

        transcript_focus(&mut tui);
        tui.key(b" p");
        show(&mut tui, "h  Hand back");
        tui.key(b"h");
        show(&mut tui, "Handed back Export plan.");
        tui.wait_for("confirmed director handling on the same lead", WAIT, |t| {
            addressed_to(t, LEAD)
                && t.shown("Director handling")
                && !t.shown("Refreshing connection…")
                && !t.shown("Unconfirmed")
        });
        assert!(prompt_inputs(&world, &director, 1).is_empty());

        // The real daemon, not the test/owner composer, attributes the input.
        // The fake Pi consumes the expected wire frame and the TUI reads the
        // actual General transcript, not a worker completion or Desk excerpt.
        let envelope = format_agent_message(LEAD, &AgentId(lead.clone()), BODY);
        world.expect_case("director", vec![pi_text_exchange(&envelope, REPLY)]);
        transcript_focus(&mut tui);
        tui.key(OPEN_PROJECTS);
        tui.wait_for(DESK, WAIT, |t| desk_page(t, DESK));
        select_project_desk_row(&mut tui, "General");
        tui.key(b"\r");
        wait_recipient(&mut tui, "director");
        assert_eq!(bridge.ok("agents.send", send), "sent");
        owner.idle(&director);
        let incoming = await_message(&mut owner, &director, "user_message_chunk", &envelope);
        assert_eq!(incoming["_meta"]["demi"]["origin"], "agent");
        assert_eq!(prompt_inputs(&world, &director, 1), vec![envelope]);

        show(&mut tui, BODY);
        show(&mut tui, REPLY);
        show(&mut tui, "Export plan · message");
        assert!(!tui.shown("<agent-message"), "{}", tui.screen());
        assert!(tui.quit().success());
        world.stop_daemon();
    }
}

#[test]
fn mobile_project_draft_refuses_live_slash_command_with_visible_explanation() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let mut tui = mobile(&world);
    new_project(&mut tui, b" n");
    tui.key(b"/compact");
    show(&mut tui, "Needs a live session");
    tui.key(b"\r");
    tui.wait_for(
        "visible refusal without consuming the local command",
        WAIT,
        |t| t.shown("Command not run:") && project_inserting(t, "/compact"),
    );
    assert!(projects(&mut owner).is_empty());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    assert!(tui.quit().success());
}

#[test]
fn mobile_project_picker_and_path_completion_only_edit_until_the_opening_is_sent() {
    const MODEL: &str = "fixture/plan-only";
    const NAME: &str = "Plan the review";
    const ANSWER: &str = "Ready for the review.";
    let mut world = World::sandbox();
    world.config("[defaults]\nthinking = 'low'\n");
    let path = world
        .path("work")
        .canonicalize()
        .unwrap()
        .join("q notes.md");
    std::fs::write(&path, "A file reference is not an attachment.").unwrap();
    let reference = format!("@\"{}\" ", path.display());
    let final_line = "Keep   this spacing.  ";
    // Selecting a file inserts a delimiter space. The shared Helix
    // newline command intentionally trims it; pasted body bytes don't.
    let opening = format!("  {NAME}\n{}\n{final_line}", reference.trim_end());
    world.scripted(json!({
        "reusable":common::pi_model_telemetry(MODEL, "off"),
        "cases":[[pi_text_exchange(&opening, ANSWER)]]
    }));
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let before = world.until("director", "reported a model", |r| {
        r["model"] == "fixture/wire"
    });
    let mut tui = mobile(&world);
    new_project(&mut tui, b" n");
    tui.wait_for("exact root and local launch hints", WAIT, |t| {
        t.shown("Under director") && t.shown("Model: Inherit") && t.shown("Thinking: Inherit · low")
    });
    assert!(project_inserting(&tui, ""));
    assert!(!tui.shown("Project details"), "{}", tui.screen());
    assert!(!addressed_to(&tui, "director"));
    assert!(projects(&mut owner).is_empty());

    // Use the shared normal-mode editor to replace a draft.
    tui.paste(b"Replace this draft");
    tui.key(&[ESC, b"%c"].concat());
    tui.key(b"/model");
    show(&mut tui, "Choose a project launch model");
    tui.key(b"\r");
    show(&mut tui, "Choose launch model");
    assert!(tui.shown("Inherit") && tui.shown("fixture/wire"));
    tui.key(MODEL.as_bytes());
    show(&mut tui, &format!("› {MODEL}  Custom"));
    tui.key(b"\r");
    tui.wait_for("saved local model, empty body", WAIT, |t| {
        project_inserting(t, "") && t.shown(&format!("Model: Request · {MODEL}"))
    });
    assert!(projects(&mut owner).is_empty());

    tui.key(b"/thinking");
    tui.key(b"\r");
    show(&mut tui, "Choose launch thinking");
    tui.key(b"hi");
    show(&mut tui, "› high");
    assert!(!tui.shown("Inherit  Harness default"));
    tui.key(b"\x7f\x7fojk ");
    show(&mut tui, "No matching levels");
    tui.key(b"\x7f\x7f\x7ff");
    show(&mut tui, "Search: of");
    show(&mut tui, "› off");
    tui.key(b"\r");
    tui.wait_for("explicit off, not Inherit, with empty body", WAIT, |t| {
        project_inserting(t, "") && t.shown("Thinking: Request · off")
    });

    tui.paste(format!("  {NAME}\n@q").as_bytes());
    show(&mut tui, "q notes.md");
    tui.key(b"\r");
    tui.wait_for(
        "Enter inserted an absolute, quoted reference in the draft",
        WAIT,
        |t| project_inserting(t, &reference),
    );
    assert!(projects(&mut owner).is_empty());
    tui.key(b"\n"); // Ctrl+j is newline, not submit.
    tui.paste(final_line.as_bytes());
    tui.wait_for("multiline body", WAIT, |t| project_inserting(t, final_line));
    // The painted field and picker rows are clickable with an existing
    // body. A row click highlights only; Enter chooses without sending.
    expand(&mut tui, "Thinking: Request");
    show(&mut tui, "Choose launch thinking");
    tui.paste(b"xh");
    show(&mut tui, "› xhigh");
    tui.key(ESC);
    tui.wait_for("cancel keeps level and draft", WAIT, |t| {
        project_inserting(t, final_line) && t.shown("Thinking: Request · off")
    });
    expand(&mut tui, "Model: Request");
    show(&mut tui, "Choose launch model");
    expand(&mut tui, "Inherit  Default:");
    show(&mut tui, "› Inherit");
    expand(&mut tui, &format!("{MODEL}  Requested"));
    show(&mut tui, &format!("› {MODEL}"));
    tui.key(b"\r");
    tui.wait_for("mouse selection preserves the existing body", WAIT, |t| {
        !t.shown("Choose launch model") && project_inserting(t, final_line)
    });
    tui.key(b"\x1b[13;1:2u\x1b[13;3:1u"); // Repeat and Alt+Enter are not starts.
    assert!(projects(&mut owner).is_empty());
    assert_eq!(
        common::sql(&world, "SELECT COUNT(*) FROM launches"),
        json!([[1]])
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());

    tui.key(b"\r");
    wait_recipient(&mut tui, NAME);
    show(&mut tui, ANSWER);
    let lead = one_project(&mut owner, &root, NAME);
    owner.idle(&lead);
    assert_eq!(owner.row(&lead)["model"], MODEL);
    assert_eq!(owner.row(&lead)["thinking"], "off");
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![opening]);
    let after = owner.row(&root);
    for field in ["model", "thinking", "lifecycle"] {
        assert_eq!(after[field], before[field], "director {field} changed");
    }
    assert!(!world.agent_dir(&root).join("events.2.log").exists());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    assert!(tui.quit().success());
    world.check_script_exit(NAME);
}

#[test]
fn mobile_repository_completion_space_then_enter_binds_the_exact_checkout() {
    const OPENING: &str = "Plan the release";
    const REPLY: &str = "No implementation started.";

    for (name, parent) in [("target x", Some("release @group")), ("release-repo", None)] {
        let mut world = World::sandbox();
        let name_in_work = if let Some(parent) = parent {
            std::fs::create_dir(world.path(&format!("work/{parent}"))).unwrap();
            format!("{parent}/{name}")
        } else {
            name.to_owned()
        };
        let source = world.init_repo(&name_in_work, "notes", "base\n", true);
        world.expect_prompt(OPENING, REPLY);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let root = ensure_director(&mut owner);
        let mut tui = mobile(&world);
        new_project(&mut tui, b" n");
        tui.paste(OPENING.as_bytes());
        tui.wait_for("the existing opening", WAIT, |t| {
            project_inserting(t, OPENING)
        });
        tui.key(&[ESC, b" cr"].concat());
        show(&mut tui, "Repository path");
        let wait_for_directory = |tui: &mut TuiPty, directory: &str| {
            let suffix = format!("{directory}/");
            tui.wait_for("the completed directory in the path editor", WAIT, |t| {
                t.shown("Repository path")
                    && t.cursor_cell()
                        .is_some_and(|(row, _)| t.screen_rows()[usize::from(row)].contains(&suffix))
            });
        };
        tui.paste(format!("@{}", world.path("work/rel").display()).as_bytes());
        let first = parent.unwrap_or(name);
        show(&mut tui, &format!("{first}/"));
        tui.key(b"\t"); // Open the selected folder instead of taking it with Enter.
        wait_for_directory(&mut tui, first);
        if parent.is_some() {
            // Still inside the closing quote: ordinary typing and Tab can
            // descend to a child, without moving the caret by hand.
            tui.key(b"tar");
            show(&mut tui, &format!("{name}/"));
            tui.key(b"\t");
            wait_for_directory(&mut tui, name);
        }
        tui.key(b" \r"); // Leave completion and choose the directory.
        tui.key(ENTER_RELEASE);
        tui.wait_for("the repository choice and unchanged opening", WAIT, |t| {
            t.shown(name) && !t.shown("Repository path") && t.shown(OPENING)
        });
        assert!(projects(&mut owner).is_empty());
        assert!(prompt_inputs(&world, &root, 1).is_empty());

        tui.key(b"\r");
        tui.wait_for(
            "verified project starts (or refuses rather than retargeting)",
            WAIT,
            |t| t.shown(REPLY) || t.shown("Start refused · draft kept"),
        );
        assert!(
            tui.shown(REPLY),
            "completion for {name:?} was refused: {}",
            tui.screen()
        );
        let lead = one_project(&mut owner, &root, OPENING);
        assert_eq!(
            owner.row(&lead)["projectRepository"],
            json!(source.canonicalize().unwrap())
        );
        assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING]);
        assert!(prompt_inputs(&world, &root, 1).is_empty());
        assert!(tui.quit().success());
        world.check_script_exit(OPENING);
    }
}

#[test]
fn workspace_free_discussion_completes_folder_and_deep_file_without_leaking_or_sending_early() {
    const OPENING: &str = "Discuss path search";
    const OPENING_REPLY: &str = "Discussion is ready.";
    const FOLDER_PROMPT: &str = "Inspect @~/code/repo/ listing";
    const FOLDER_REPLY: &str = "Folder reference noted.";
    const FILE_PROMPT: &str = "Read @\"~/code/repo/src/deep folder/parser/file.py\" ok";
    const FILE_REPLY: &str = "File reference noted.";
    const PRIVATE_FILE_BODY: &str = "PRIVATE_FILE_CONTENT_MUST_NOT_REACH_THE_PROMPT";

    let mut world = World::sandbox();
    let file = world.path("home/code/repo/src/deep folder/parser/file.py");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, PRIVATE_FILE_BODY).unwrap();
    world.expect_case(
        "worker",
        vec![
            pi_text_exchange(OPENING, OPENING_REPLY),
            pi_text_exchange(FOLDER_PROMPT, FOLDER_REPLY),
            pi_text_exchange(FILE_PROMPT, FILE_REPLY),
        ],
    );
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let mut tui = mobile(&world); // 28×54: keep the real conversation narrow.
    new_project(&mut tui, b" n");
    tui.paste(OPENING.as_bytes());
    tui.key(b"\r");
    wait_recipient(&mut tui, OPENING);
    show(&mut tui, OPENING_REPLY);

    let lead = one_project(&mut owner, &root, OPENING);
    assert!(owner.row(&lead)["workspaceId"].is_null());
    assert!(owner.row(&lead)["projectRepository"].is_null());
    assert_eq!(
        common::sql(&world, "SELECT COUNT(*) FROM workspaces"),
        json!([[0]])
    );
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING]);
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    wait_recipient(&mut tui, OPENING);

    // A fast Enter burst accepts the folder token once, but never submits it.
    tui.key(b"i");
    tui.paste(b"Inspect @~/code/rep");
    tui.wait_for("repo folder suggestion", WAIT, |t| {
        t.inserting("Inspect @~/code/rep") && t.shown("repo/")
    });
    tui.send(b"\r\r");
    tui.wait_for(
        "rapid Enter leaves the selected folder in the composer",
        WAIT,
        |t| {
            addressed_to(t, OPENING)
                && t.shown("INSERT")
                && composer_row_shows(t, "Inspect @~/code/repo/")
        },
    );
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![OPENING]);
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    tui.key(ENTER_RELEASE);
    tui.paste(b"listing");
    tui.wait_for("folder token remains editable", WAIT, |t| {
        t.inserting(FOLDER_PROMPT)
    });
    tui.key(b"\r");
    show(&mut tui, FOLDER_REPLY);
    owner.idle(&lead);
    assert_eq!(
        prompt_inputs(&world, &lead, 1),
        vec![OPENING, FOLDER_PROMPT]
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    wait_recipient(&mut tui, OPENING);

    // A missing path is only a local suggestion failure. Esc keeps the draft;
    // then replace it with the owner's deep-file search in the same chat.
    tui.key(b"i");
    tui.paste(b"Keep this @~/code/missing");
    tui.wait_for("missing path is visible without submission", WAIT, |t| {
        t.shown("No matching path") && composer_row_shows(t, "Keep this @~/code/missing")
    });
    tui.key(ESC);
    tui.wait_for(
        "Esc dismisses completion and preserves the draft",
        WAIT,
        |t| {
            addressed_to(t, OPENING)
                && !t.shown("No matching path")
                && composer_row_shows(t, "Keep this @~/code/missing")
        },
    );
    assert_eq!(
        prompt_inputs(&world, &lead, 1),
        vec![OPENING, FOLDER_PROMPT]
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    tui.key(&[ESC, b"%c"].concat());
    tui.wait_for("replace the canceled draft", WAIT, |t| t.inserting(""));

    tui.paste(b"Read @~/code/rep");
    tui.wait_for("folder for the deep file search", WAIT, |t| {
        t.inserting("Read @~/code/rep") && t.shown("repo/")
    });
    tui.key(b"\t");
    tui.wait_for("Tab opens the folder without sending", WAIT, |t| {
        addressed_to(t, OPENING) && t.inserting("Read @~/code/repo/") && t.shown("src/")
    });
    tui.paste(b"file.py");
    tui.wait_for("owner example searches a deeper file", WAIT, |t| {
        t.inserting("Read @~/code/repo/file.py") && t.shown("deep folder/parser/file.py")
    });
    let file_reference = "@\"~/code/repo/src/deep folder/parser/file.py\"";
    let selected_file = format!("Read {file_reference} ");
    tui.key(b"\r");
    tui.wait_for("deep file is quoted and filled, not sent", WAIT, |t| {
        addressed_to(t, OPENING)
            && t.shown("INSERT")
            && composer_row_shows(t, selected_file.trim_end())
    });
    assert_eq!(
        prompt_inputs(&world, &lead, 1),
        vec![OPENING, FOLDER_PROMPT]
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    tui.key(ENTER_RELEASE);
    tui.paste(b"ok");
    tui.wait_for(
        "quoted reference remains in the conversation draft",
        WAIT,
        |t| t.inserting(FILE_PROMPT),
    );
    assert!(!tui.shown(PRIVATE_FILE_BODY));
    assert_eq!(
        prompt_inputs(&world, &lead, 1),
        vec![OPENING, FOLDER_PROMPT]
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    tui.key(b"\r");
    show(&mut tui, FILE_REPLY);
    owner.idle(&lead);

    assert_eq!(
        prompt_inputs(&world, &lead, 1),
        vec![OPENING, FOLDER_PROMPT, FILE_PROMPT]
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    assert!(!tui.shown(PRIVATE_FILE_BODY));
    assert!(tui.quit().success());
    world.check_script_exit(OPENING);
}

#[test]
fn new_project_repository_journey() {
    const NAME: &str = "Plan exports";
    const REPLY: &str = "Options noted. No work started.";
    const TASK: &str = "Implement the owner-approved export plan.";
    const DONE: &str = "Done in isolation.";
    const SPACES: &str = "SELECT COUNT(*) FROM workspaces";

    for (cols, rows, outside) in [
        (54, 28, "external storage with spaces"),
        (120, 24, "outside"),
        (
            40,
            22,
            "repository collection outside the TUI launch directory",
        ),
    ] {
        let mut world = World::sandbox();
        let original = world.init_repo("original checkout", "notes", "base\n", true);
        let outside = world.path(outside);
        std::fs::create_dir(&outside).unwrap();
        let external = outside.join("external checkout");
        world.jj(
            &original,
            &["workspace", "add", "-r", "main", external.to_str().unwrap()],
        );
        let chosen = external.canonicalize().unwrap();
        let nested = external.join("not the root");
        std::fs::create_dir(&nested).unwrap();
        world.expect_prompt(NAME, REPLY);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let root = ensure_director(&mut owner);
        let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
        wait_recipient(&mut tui, "director");
        new_project(&mut tui, b" n");
        tui.wait_for("the unbound repository row advertises /repo", WAIT, |t| {
            t.screen_rows()
                .iter()
                .any(|row| row.contains("Repository · none") && row.contains("/repo"))
        });

        tui.key(b"/repo");
        tui.wait_for("New project slash completion offers /repo", WAIT, |t| {
            t.screen_rows()
                .iter()
                .any(|row| row.starts_with('│') && row.contains("/repo"))
        });
        tui.key(b"\r");
        show(&mut tui, "Repository path");
        assert!(!tui.shown("Enter send"));
        tui.paste(format!("@\"{}", outside.join("ext").display()).as_bytes());
        show(&mut tui, "external checkout");
        tui.key(b"\r"); // Finish the token, leaving the filled field for review.
        tui.key(ENTER_RELEASE);
        tui.wait_for("exact external checkout choice is painted", WAIT, |t| {
            t.shown("Repository path") && t.shown("external checkout/") && t.shown("Enter choose")
        });
        tui.key(b"\r"); // Choose the exact repository locally, not the project.
        tui.key(ENTER_RELEASE);
        tui.wait_for("selected external checkout in local draft", WAIT, |t| {
            t.shown("external checkout") && !t.shown("Repository path")
        });
        assert!(projects(&mut owner).is_empty());
        assert_eq!(common::sql(&world, SPACES), json!([[0]]));

        tui.paste(NAME.as_bytes());
        tui.wait_for("opening text after selecting source", WAIT, |t| {
            project_inserting(t, NAME)
        });
        tui.key(&[ESC, b" cr"].concat());
        show(&mut tui, "Repository path");
        tui.paste(format!("@{}", world.path("work/orig").display()).as_bytes());
        show(&mut tui, "original checkout");
        tui.key(ESC);
        tui.wait_for("cancel preserves path and opening text", WAIT, |t| {
            t.shown("external checkout") && t.shown(NAME) && !t.shown("Repository path")
        });
        if cols == 40 {
            assert!(
                tui.screen_rows()
                    .iter()
                    .any(|row| row.contains("Repository ·")
                        && row.contains("external checkout")
                        && !row.contains("/repo")),
                "{}",
                tui.screen()
            );
        }
        tui.key(b" cs");
        tui.wait_for("stash keeps prompt and repository together", WAIT, |t| {
            t.shown("Repository · none") && t.shown("Stashed") && !t.shown(NAME)
        });
        tui.key(b" cs");
        tui.wait_for(
            "restore returns the original prompt and repository",
            WAIT,
            |t| t.shown("external checkout") && t.shown(NAME) && !t.shown("Stashed"),
        );

        tui.key(b" cr");
        show(&mut tui, "Repository path");
        tui.key(b"\x18"); // Ctrl+x: clear only the repository choice.
        tui.wait_for("clear returns to an unbound, unsent opening", WAIT, |t| {
            t.shown("Repository · none") && t.shown(NAME) && !t.shown("Repository path")
        });
        assert!(projects(&mut owner).is_empty());

        expand(&mut tui, "/repo");
        show(&mut tui, "Repository path");
        tui.paste(nested.to_str().unwrap().as_bytes());
        tui.key(b"\r");
        tui.key(ENTER_RELEASE);
        show(&mut tui, "not the root");
        tui.key(b"\r");
        tui.key(ENTER_RELEASE);
        tui.wait_for(
            "invalid target refused with draft and target intact",
            WAIT,
            |t| {
                t.shown("Start refused · draft kept")
                    && (t.shown("registered JJ checkout") || t.shown("exact root"))
                    && t.shown(NAME)
                    && t.shown("not the root")
            },
        );
        assert!(projects(&mut owner).is_empty());
        assert_eq!(common::sql(&world, SPACES), json!([[0]]));

        tui.key(b" cr");
        show(&mut tui, "Repository path");
        // Ordinary Space in the focused field belongs to the path, even
        // though the underlying draft is in Normal mode.
        tui.key(external.to_str().unwrap().as_bytes());
        tui.key(b"\r");
        tui.key(ENTER_RELEASE);
        tui.wait_for("corrected draft with selected source", WAIT, |t| {
            t.shown("external checkout") && t.shown(NAME) && !t.shown("Repository path")
        });
        assert!(
            !tui.shown("Start refused · draft kept") && !tui.shown("exact root"),
            "obsolete repository refusal after choosing a different source: {}",
            tui.screen()
        );
        assert!(projects(&mut owner).is_empty());
        assert!(prompt_inputs(&world, &root, 1).is_empty());
        tui.key(b"\r");
        wait_recipient(&mut tui, NAME);
        show(&mut tui, REPLY);
        let lead = one_project(&mut owner, &root, NAME);
        assert_eq!(owner.row(&lead)["projectRepository"], json!(chosen));
        assert_eq!(prompt_inputs(&world, &lead, 1), vec![NAME]);
        assert!(prompt_inputs(&world, &root, 1).is_empty());
        assert_eq!(common::sql(&world, SPACES), json!([[0]]));

        transcript_focus(&mut tui);
        tui.key(OPEN_PROJECTS);
        select_project_desk_row(&mut tui, NAME);
        tui.key(b"\r");
        tui.wait_for("Overview distinguishes source from placement", WAIT, |t| {
            t.shown("No workspace") && t.shown("external checkout")
        });
        // The fake harness does not make tool calls. Drive the same bound RPC
        // an explicitly authorized implementation would use, not another UI send.
        let mut planner = world.agent_client(&lead);
        let mut placement = json!({"role":"worker", "task":TASK, "cwd":original,
            "workspace":{"kind":"isolated", "base":"main"}});
        assert!(planner.request("agents.spawn", placement.clone()).is_err());
        assert_eq!(common::sql(&world, SPACES), json!([[0]]));
        let implementation = gate_before_assistant(&world, "worker", pi_text_exchange(TASK, DONE));
        placement["cwd"] = json!(chosen);
        let worker = planner.id("agents.spawn", placement);
        let release = implementation.wait_for_peer();
        assert_eq!(prompt_inputs(&world, &worker, 1), vec![TASK]);
        let worker = owner.row(&worker);
        assert_eq!(worker["parentId"], lead);
        assert_ne!(worker["cwd"], json!(chosen));
        assert!(worker["workspaceId"].is_string());
        let workspace_label = format!("ws:{}", worker["jjWorkspace"].as_str().unwrap());
        tui.wait_for(
            "isolated worker appears separately in Overview",
            WAIT,
            |t| {
                t.shown("external checkout")
                    && t.shown(&workspace_label)
                    && !t.shown("Implementer")
                    && !t.shown("see Desk")
            },
        );
        assert!(tui.quit().success());
        // End the disposable run while the fake child is still busy. The
        // journey witnesses placement, not an unsolicited result/lead turn.
        world.stop_daemon();
        drop(release);
    }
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
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(&mut tui, text);
    tui.key(b"\r");
    let selected_lead = format!("› {text}");
    tui.wait_for("new TUI can still open the registered lead", WAIT, |t| {
        desk_page(t, &overview) && t.shown(selected_lead.as_str())
    });
    assert!(!tui.shown("First prompt"), "{}", tui.screen());
    tui.key(b"\r");
    wait_recipient(&mut tui, text);
    assert!(tui.quit().success());
    assert_eq!(prompt_inputs(&world, &lead, 1), vec![text]);
    assert!(!world.agent_dir(&lead).join("events.2.log").exists());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
}

#[test]
fn mobile_depth_refusal_keeps_the_exact_local_draft_without_a_project_or_prompt() {
    let mut world = World::sandbox();
    world.config("[limits]\nmax_depth = 0\n");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let text = "Do not lose   this draft";
    for (rows, cols) in [(22, 40), (40, 40), (28, 54), (24, 80), (24, 120)] {
        let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
        wait_recipient(&mut tui, "director");
        new_project(&mut tui, b" n");
        tui.wait_for(
            "helpful labels and a bottom conversation cursor",
            WAIT,
            |t| {
                t.shown("Under director")
                    && t.shown("Model: Inherit")
                    && t.shown("Thinking: Inherit")
                    && project_inserting(t, "")
                    && t.cursor_cell()
                        .is_some_and(|(row, _)| row >= rows.saturating_sub(5))
            },
        );
        tui.paste(text.as_bytes());
        tui.wait_for("exact unsent text", WAIT, |t| project_inserting(t, text));
        tui.key(b"\r");
        tui.wait_for("daemon depth refusal, with the same draft", WAIT, |t| {
            project_inserting(t, text)
                && t.shown("Start refused · draft kept")
                && t.shown("maximum dispatch depth exceeded")
        });
        assert!(projects(&mut owner).is_empty());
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
    }
    assert!(projects(&mut owner).is_empty());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    assert_eq!(
        owner.ok("agents.list", json!({})).as_array().unwrap().len(),
        1
    );
}
