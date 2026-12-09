//! The owner picks artifacts from one project subtree through the real TUI.

use std::fs;
use std::net::{Ipv4Addr, TcpListener};

use serde_json::{Value, json};

mod common;
#[allow(dead_code, reason = "this journey uses only the PTY client helper")]
#[path = "common/pty.rs"]
mod pty;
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
    fs::write(stage.join("report.md"), "# Review notes\n").unwrap();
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

fn choose_chat(terminal: &mut TuiPty, name: &str) {
    terminal.send(b" w");
    let project_row = format!("{name} · idle");
    terminal.wait_for("project chooser", WAIT, |t| {
        t.shown("Projects") && t.shown(&project_row)
    });
    let (row, col) = terminal
        .screen_rows()
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            row.find(&project_row)
                .map(|at| (y + 1, row[..at].chars().count() + 1))
        })
        .expect("project row");
    terminal.send(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
    terminal.wait_for("selected project chat", WAIT, |t| {
        t.shown(&format!("to {name} ·"))
    });
}

#[test]
fn owner_picks_descendant_receipts_and_reopens_after_leaf_removal() {
    let mut world = World::socket_only();
    let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    world.config(format!(
        "[artifacts]\nport = {}\n",
        reservation.local_addr().unwrap().port()
    ));
    drop(reservation);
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

    let mut terminal = TuiPty::spawn(&world, 28, 120, &[("TERM", "xterm-256color")]);
    terminal.wait_for("director chat", WAIT, |t| t.shown("to director ·"));
    choose_chat(&mut terminal, "review-lead");
    terminal.send(b" a");
    terminal.wait_for("subtree picker with all three generations", WAIT, |t| {
        t.shown("Artifacts · review-lead")
            && t.shown("review-lead · Review summary  [report]")
            && t.shown("review-child · Review summary  [report]")
            && t.shown("review-leaf · Review summary  [report]")
            && t.shown("1/3 ·")
    });
    assert!(!terminal.shown("other-project · Review summary"));
    assert!(terminal.shown(project_receipts[0]["url"].as_str().unwrap()));
    terminal.send(b"j");
    terminal.wait_for("URL follows keyboard selection", WAIT, |t| {
        t.shown("2/3 ·") && t.shown(project_receipts[1]["url"].as_str().unwrap())
    });
    // Don't press Enter/y: the production copy action writes to the OS clipboard.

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
    terminal.send(b" a");
    terminal.wait_for("fresh list has only the surviving subtree", WAIT, |t| {
        t.shown("Artifacts · review-lead") && t.shown("1/2 ·")
    });
    assert!(!terminal.shown("review-leaf ·"));
    assert!(!terminal.shown("other-project · Review summary"));
    terminal.quit();
}
