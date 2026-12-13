//! The owner picks artifacts from one project subtree through the real TUI.

use std::{collections::HashSet, fs};

use serde_json::{Value, json};

use crate::{
    artifacts::{Shelf, open_unrooted_desk_chat, selected_receipt_shown},
    common, pty,
};
use common::{WAIT, World};
use pty::TuiPty;

fn spawn(world: &World, name: &str, parent: Option<&str>) -> String {
    let mut caller = parent.map_or_else(|| world.client(), |id| world.agent_client(id));
    let id = caller.id(
        "agents.spawn",
        json!({"role":"worker", "name":name, "cwd":world.path("work")}),
    );
    assert_eq!(world.idle(name)["parentId"].as_str(), parent);
    id
}

fn publish(world: &World, creator: &str, key: &str, title: &str) {
    let stage = world
        .path("home/data/demi/artifacts/v1/stage")
        .join(creator)
        .join(key);
    fs::create_dir(&stage).unwrap();
    fs::write(
        stage.join("report.md"),
        format!("# Review notes for {creator}/{key}\n"),
    )
    .unwrap();
    world.agent_client(creator).ok(
        "artifacts.publish",
        json!({"key": key, "title": title, "entry":"report.md", "files": ["report.md"]}),
    );
}

fn owner_list(world: &World, creator: Option<&str>) -> Vec<Value> {
    let mut args = vec!["data", "artifacts", "ls", "--json"];
    if let Some(id) = creator {
        args.extend(["--creator", id]);
    }
    let data: Value = serde_json::from_str(&world.ok(&args)).unwrap();
    assert_eq!(data["status"], "ready", "{}", world.daemon_logs());
    data["receipts"].as_array().unwrap().clone()
}

#[test]
fn owner_picks_descendant_receipts_and_reopens_after_leaf_removal() {
    let mut world = World::socket_only();
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);

    let lead = spawn(&world, "review-lead", None);
    let child = spawn(&world, "review-child", Some(&lead));
    let leaf = spawn(&world, "review-leaf", Some(&child));
    let outside = spawn(&world, "other-project", None);
    for id in [&lead, &child, &leaf, &outside] {
        publish(&world, id, "report", "Review summary");
    }
    let all = owner_list(&world, None);
    assert_eq!(all.len(), 4);
    assert_eq!(owner_list(&world, Some(&lead)).len(), 1);
    let project_receipts: Vec<_> = all
        .iter()
        .filter(|receipt| receipt["creator"] != outside)
        .collect();
    assert_eq!(project_receipts.len(), 3);
    let mut links = HashSet::new();
    for receipt in &all {
        let url = shelf.path(receipt["url"].as_str().unwrap());
        assert!(links.insert(url), "same link issued to distinct creators");
        let creator = receipt["creator"].as_str().unwrap();
        let key = receipt["key"].as_str().unwrap();
        let payload = url.replacen("/r/", "/b/", 1);
        assert_ne!(url, payload);
        assert!(
            shelf
                .get(&format!("{payload}report.md"), 200)
                .contains(&format!("Review notes for {creator}/{key}"))
        );
    }

    let mut terminal = TuiPty::spawn(&world, 28, 120, &[("TERM", "xterm-256color")]);
    open_unrooted_desk_chat(&mut terminal, "review-lead");
    terminal.send(b" pa");
    terminal.wait_for(
        "subtree picker with all three generations and exact first receipt",
        WAIT,
        |t| {
            t.shown("Artifacts · review-lead")
                && t.shown("Scope: review-lead · subtree · 3 agents")
                && t.shown(&format!("Root ID: {lead}"))
                && t.shown("review-lead · Review summary  [report]")
                && t.shown("review-child · Review summary  [report]")
                && t.shown("review-leaf · Review summary  [report]")
                && t.shown("1/3 · URL ready")
                && selected_receipt_shown(t, project_receipts[0])
        },
    );
    assert!(!terminal.shown("other-proje")); // name may be clipped in the picker
    terminal.send(b"j");
    terminal.wait_for(
        "exact second receipt follows keyboard selection",
        WAIT,
        |t| t.shown("2/3 · URL ready") && selected_receipt_shown(t, project_receipts[1]),
    );
    // Receipt identity and the corresponding served URLs were checked without
    // Enter/y, which would also overwrite the real desktop clipboard.

    publish(&world, &leaf, "update", "Fresh leaf notes");
    terminal.send(b"\x12");
    terminal.wait_for("explicit refresh lists new publication", WAIT, |t| {
        t.shown("1/4 ·") && t.shown("review-leaf · Fresh leaf notes")
    });
    world.check_script_exit("review-leaf");
    world.ok(&["agent", "remove", "review-leaf"]);
    terminal.wait_for("reaped descendant invalidates the open scope", WAIT, |t| {
        t.shown("Artifact scope changed") && !t.shown("Artifacts · review-lead")
    });
    let surviving = owner_list(&world, None);
    assert_eq!(surviving.len(), 3);
    assert!(surviving.iter().all(|r| r["creator"] != leaf));
    let first_surviving = surviving.iter().find(|r| r["creator"] != outside).unwrap();
    terminal.send(b" pa");
    terminal.wait_for("fresh list has only the surviving subtree", WAIT, |t| {
        t.shown("Artifacts · review-lead")
            && t.shown("Scope: review-lead · subtree · 2 agents")
            && t.shown(&format!("Root ID: {lead}"))
            && t.shown("1/2 · URL ready")
            && selected_receipt_shown(t, first_surviving)
    });
    assert!(!terminal.shown("review-leaf ·"));
    assert!(!terminal.shown("other-proje"));
    terminal.quit();
}
