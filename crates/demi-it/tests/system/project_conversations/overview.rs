//! Navigate a mixed project tree through the real CLI, daemon and TUI.
use super::*;

const OVERVIEW: &str = "Atlas / Overview";
const DRAFT: &str = "Unsent General note";
const EAST: &str = "Scout east";
const WEST: &str = "Scout west";

fn enter_overview(tui: &mut TuiPty) {
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(tui, LEAD);
    tui.key(b"\r");
    tui.wait_for(OVERVIEW, WAIT, |t| {
        desk_page(t, OVERVIEW) && t.shown("› Atlas · lead chat")
    });
}

fn worker(world: &World, parent: &str, name: &str, folder: &str) -> String {
    let cwd = world.path(folder);
    std::fs::create_dir_all(&cwd).unwrap();
    world.agent_client(parent).id(
        "agents.spawn",
        json!({"role":"worker", "cwd":cwd, "name":name}),
    )
}

#[test]
fn overview_distinguishes_direct_worker_chats_and_keeps_general_draft() {
    for (rows, cols) in [(24, 120), (28, 54), (22, 40)] {
        let mut world = World::sandbox();
        world.start_daemon(&[]);
        let mut owner = world.client();
        let root = ensure_director(&mut owner);
        let lead = spawn_lead(&world, &root, LEAD);
        let competing = spawn_lead(&world, &root, OTHER);
        let east = worker(&world, &lead, EAST, "work/east");
        let west = worker(&world, &lead, WEST, "work/west");
        let nested = worker(&world, &west, "Nested", "work/nested");
        for id in [&east, &west, &nested] {
            owner.idle(id);
        }
        assert_ne!(east, west);
        assert_eq!(owner.row(&east)["parentId"], lead);
        assert_eq!(owner.row(&west)["parentId"], lead);
        assert_eq!(owner.row(&nested)["parentId"], west);
        assert_eq!(owner.row(&competing)["parentId"], root);

        let mut tui = TuiPty::spawn(&world, rows, cols, &[]);
        wait_recipient(&mut tui, "director");
        tui.key(b"i");
        tui.paste(DRAFT.as_bytes());
        tui.wait_for("draft bound to General", WAIT, |t| t.inserting(DRAFT));
        transcript_focus(&mut tui);
        enter_overview(&mut tui);
        show(&mut tui, "Project · director handling");
        for absent in [
            "Nested",
            OTHER,
            "First prompt",
            "Implementer",
            "No discussions yet",
            "see Desk",
            DRAFT,
        ] {
            assert!(
                !tui.shown(absent),
                "{cols}×{rows}: {absent}\n{}",
                tui.screen()
            );
        }
        tui.key(b"?");
        show(&mut tui, "Project Overview");
        show(&mut tui, "Open the selected row");
        tui.key(ESC);
        show(&mut tui, OVERVIEW);
        tui.key(ESC);
        tui.wait_for("Esc returns to Desk", WAIT, |t| desk_page(t, DESK));
        // Desk still owns deeper disclosure; reopening Overview does not
        // depend on whether the Desk is collapsed.
        tui.key(b"\x1b[C");
        show(&mut tui, "Nested");
        tui.key(b"\x1b[D");
        tui.wait_for("Desk collapse hides descendants", WAIT, |t| {
            desk_page(t, DESK) && !t.shown("Nested")
        });
        tui.key(b"\r");
        show(&mut tui, OVERVIEW);

        tui.key(b" p");
        show(&mut tui, "Take over");
        tui.key(b"h");
        tui.wait_for("handler changed without leaving Overview", WAIT, |t| {
            desk_page(t, OVERVIEW) && t.shown("Project · You handling")
        });
        assert_eq!(
            owner.ok("project.authority", json!({"leadId":lead}))["authority"]["handler"],
            "owner"
        );

        for (id, name, folder, input, reply, unrelated) in [
            (
                &west,
                WEST,
                "/west",
                "Check west",
                "West-only reply",
                "East-only reply",
            ),
            (
                &east,
                EAST,
                "/east",
                "Check east",
                "East-only reply",
                "West-only reply",
            ),
        ] {
            select_desk_row(&mut tui, OVERVIEW, name);
            assert!(
                tui.screen_rows().windows(2).any(|pair| {
                    pair[0].starts_with(&format!("› {name} "))
                        && pair[0].trim_end().ends_with("Idle")
                        && pair[1].contains(folder)
                }),
                "actual state and checkout for {name} at {cols}×{rows}\n{}",
                tui.screen()
            );
            tui.key(b"\r");
            wait_recipient(&mut tui, name);
            world.expect_prompt(input, reply);
            let result = format!(
                "<agent-result id=\"{id}\" name=\"{name}\" turn=\"1\" status=\"done\" prompted_by=\"owner\" prompt=\"{input}\">\n{reply}\n</agent-result>"
            );
            let mut exchange = pi_text_exchange(&result, &format!("Recorded {name}"));
            exchange["expect"]["streamingBehavior"] = json!("followUp");
            world.expect_case("worker", vec![exchange]);
            send(&mut tui, input);
            tui.wait_for(&format!("scripted reply from {name}"), WAIT, |t| {
                addressed_to(t, name) && t.shown(reply) && !t.shown(unrelated)
            });
            transcript_focus(&mut tui);
            enter_overview(&mut tui);
        }
        tui.key(ESC);
        tui.wait_for("return to Desk", WAIT, |t| desk_page(t, DESK));
        tui.key(ESC);
        choose_project(&mut tui, "director");
        tui.key(b"i");
        tui.wait_for("unsent draft returns to General only", WAIT, |t| {
            t.inserting(DRAFT)
        });
        assert!(prompt_inputs(&world, &root, 1).is_empty());
        assert_eq!(prompt_inputs(&world, &east, 1), vec!["Check east"]);
        assert_eq!(prompt_inputs(&world, &west, 1), vec!["Check west"]);
        assert!(tui.quit().success());
    }
}
