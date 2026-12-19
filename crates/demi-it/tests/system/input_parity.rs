//! A local project draft cannot dispatch the selected General's commands.
use crate::{
    common::{self, WAIT, World},
    pty::TuiPty,
};
use serde_json::json;

#[test]
fn new_project_draft_does_not_borrow_the_selected_general_prompt_command() {
    let mut world = World::sandbox();
    let mut telemetry = common::pi_telemetry();
    let commands = telemetry
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|step| step["expect"]["type"] == "get_commands")
        .unwrap();
    commands["emit"][0]["reply"]["data"]["commands"] = json!([{
        "name":"review", "source":"prompt", "description":"Fixture prompt template"
    }]);
    world.scripted_role("director", json!({"reusable":telemetry,"cases":[]}));
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = common::ensure_director(&mut owner);
    owner.idle(&root);
    let commands = owner.ok("agents.commands", json!({"id":root}));
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "review" && c["source"] == "prompt")
    );

    let mut tui = TuiPty::spawn(&world, 28, 54, &[("TERM", "xterm-256color")]);
    tui.wait_for("General", WAIT, |t| t.shown("To director"));
    tui.key(b" n");
    tui.wait_for("local composer", WAIT, |t| {
        t.shown("New project") && t.shown("INSERT")
    });
    tui.key(b"/review\r");
    tui.wait_for("command stays local", WAIT, |t| {
        t.shown("Command not run: no project session")
            && t.screen_rows().iter().any(|row| row.trim() == "/review")
    });
    assert_eq!(world.rows().len(), 1, "New project must not create a lead");
    let wire = std::fs::read_to_string(world.agent_dir(&root).join("events.1.log")).unwrap();
    assert!(!wire.contains("\"type\":\"prompt\""), "{wire}");
    assert!(tui.quit().success());
}
