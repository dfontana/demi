use super::*;

fn name_config(w: &World, name: Option<&str>) {
    w.config(name.map_or_else(String::new, |name| format!("[director]\nname = '{name}'\n")));
}

fn persisted_director_state(w: &World) -> Vec<Value> {
    [
        "agents",
        "admissions",
        "launches",
        "requests",
        "request_routes",
        "turn_results",
        "result_routes",
        "result_sources",
        "lead_reply_attention",
    ]
    .into_iter()
    .map(|table| sql(w, &format!("SELECT * FROM {table} ORDER BY rowid")))
    .collect()
}

fn launch_session(w: &World, id: &str, launch: u32) -> Value {
    let manifest: Value = serde_json::from_slice(
        &fs::read(w.agent_dir(id).join(format!("launch.{launch}.json"))).unwrap(),
    )
    .unwrap();
    manifest["argv"]
        .as_array()
        .unwrap()
        .windows(2)
        .find(|args| args[0] == "--session")
        .expect("Pi session argument")[1]
        .clone()
}

fn refused_startup(w: &World) -> String {
    let log = w.path("refused-startup.log");
    let mut cmd = Command::new(BIN);
    w.env(&mut cmd);
    let mut child = cmd
        .arg("daemon")
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let ended = wait(|| child.try_wait().unwrap().is_some());
    if !ended {
        child.kill().unwrap();
    }
    let status = child.wait().unwrap();
    assert!(ended && !status.success(), "startup must refuse");
    fs::read_to_string(log).unwrap()
}

#[test]
fn configured_name_renames_an_existing_director_without_replacing_or_replaying_it() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let old = c.ok("director.ensure", json!({}));
    assert_eq!(
        old["name"], "director",
        "backward-compatible new-session default"
    );
    let id = old["id"].as_str().unwrap().to_owned();
    c.idle(&id);
    w.expect_case(
        "director",
        vec![pi_text_exchange(
            "record original history",
            "original history",
        )],
    );
    c.ok(
        "agents.send",
        json!({"id":id,"text":"record original history"}),
    );
    c.idle(&id);
    assert!(
        c.messages(&id)
            .iter()
            .any(|(kind, text)| kind == "agent_message_chunk" && text == "original history")
    );
    let original_session = sql(
        &w,
        &format!("SELECT session_ref FROM agents WHERE id='{id}'"),
    );
    let mut director = w.agent_client(&id);
    let child = director.id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work")}),
    );
    c.idle(&child);
    w.expect_case(
        "director",
        vec![delivered(
            &mut c,
            &child,
            1,
            "first report",
            "received first report",
        )],
    );
    w.expect_prompt(&agent_msg("director", &id, "worker task"), "first report");
    director.ok("agents.send", json!({"id":child,"text":"worker task"}));
    c.idle(&child);
    // Await the director's result-push reply: the push is delivered after
    // the child settles, so the director's row can still be idle first.
    assert!(wait(|| c.messages(&id).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text == "received first report")));
    c.idle(&id);
    let launches = sql(&w, "SELECT COUNT(*) FROM launches");
    let first_session = launch_session(&w, &id, 1);
    let pid = common::pi_pid(&w, &id, 1);
    name_config(&w, Some("Demi"));
    assert_eq!(
        c.ok("director.ensure", json!({}))["name"],
        "director",
        "not live-reloaded with limits"
    );
    w.kill_daemon();
    w.start();
    c = w.client();
    common::wait_for_child_exit(pid);
    // The metadata is renamed at startup, even before a TUI calls ensure.
    let renamed = c.row(&id);
    assert_eq!(renamed["name"], "Demi");
    assert_eq!(renamed["lifecycle"]["state"], "interrupted");
    assert_eq!(c.row(&child)["lifecycle"]["state"], "interrupted");
    assert_eq!(
        sql(
            &w,
            &format!("SELECT session_ref FROM agents WHERE id='{id}'")
        ),
        original_session
    );
    assert_eq!(
        c.ok("director.ensure", json!({})),
        json!({"id":id,"name":"Demi"})
    );
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM launches"), launches);
    assert_eq!(c.row(&child)["parentId"], id);
    assert_eq!(c.row(&child)["name"], "w1");
    assert!(
        c.messages(&id)
            .iter()
            .any(|(kind, text)| kind == "agent_message_chunk" && text == "original history")
    );
    let spec: Value = serde_json::from_str(
        sql(&w, &format!("SELECT spec FROM agents WHERE id='{id}'"))[0][0]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(spec["name"], "Demi");
    // CLI name lookup, worker dispatch and message attribution use the same row.
    let mut show = Command::new(BIN);
    w.env(&mut show);
    let out = show.args(["data", "transcript", "Demi"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("original history"));
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM launches"), launches);
    // Queries above are not permission to relaunch. Resume the renamed
    // director explicitly, on its original Pi session, without replaying it.
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert_eq!(launch_session(&w, &id, 2), first_session);
    assert_eq!(
        c.user_texts(&id)
            .iter()
            .filter(|text| *text == "record original history")
            .count(),
        1
    );
    let mut director = w.agent_client(&id);
    w.expect_case(
        "director",
        vec![delivered(
            &mut c,
            &child,
            2,
            "worker read the renamed sender",
            "received second report",
        )],
    );
    w.expect_prompt(
        &agent_msg("Demi", &id, "named director message"),
        "worker read the renamed sender",
    );
    director.ok(
        "agents.send",
        json!({"id":child,"text":"named director message"}),
    );
    assert!(wait(|| c.messages(&child).iter().any(|(kind, text)| kind
        == "user_message_chunk"
        && text.contains("from=\"Demi\""))));
    assert!(wait(|| c
        .messages(&child)
        .iter()
        .any(|(kind, text)| kind == "agent_message_chunk"
            && text == "worker read the renamed sender")));
    c.idle(&child);
    assert!(wait(|| c.messages(&id).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text == "received second report")));
    c.idle(&id);
    let next = c.ok("director.new", json!({}));
    assert_ne!(next["id"], id);
    assert_eq!(next["name"], "Demi");
    assert_eq!(c.row(&child)["parentId"], next["id"]);
    let retired = c.row(&id);
    assert_eq!(retired["role"], "worker");
    assert!(
        retired["name"]
            .as_str()
            .unwrap()
            .starts_with("director-retired-")
    );
    let retired_spec: Value = serde_json::from_str(
        sql(&w, &format!("SELECT spec FROM agents WHERE id='{id}'"))[0][0]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retired_spec["name"], retired["name"]);
    let next_id = next["id"].as_str().unwrap().to_owned();
    c.idle(&next_id);
    // Removing the optional setting preserves persisted identity; an explicit
    // name='director' resets it, while new default sessions use 'director'.
    name_config(&w, None);
    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(c.row(&next_id)["name"], "Demi");
    assert_eq!(c.row(&next_id)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&next_id).join("launch.2.json").exists());
    c.ok("agents.resume", json!({"id":next_id}));
    c.idle(&next_id);
    assert_eq!(c.ok("director.new", json!({}))["name"], "director");
}

#[test]
fn configured_name_applies_to_first_session_and_collisions_refuse_without_renaming_workers() {
    let mut w = World::new();
    name_config(&w, Some("Demi"));
    w.start();
    let mut c = w.client();
    let conflict = c.id(
        "agents.spawn",
        json!({"role":"worker","name":"Demi","cwd":w.path("work")}),
    );
    c.idle(&conflict);
    let error = c.request("director.ensure", json!({})).unwrap_err();
    assert!(
        error.to_string().contains("already used by agent"),
        "{error}"
    );
    assert_eq!(c.row(&conflict)["name"], "Demi");
    c.ok("agents.stop", json!({"id":conflict,"mode":"kill"}));
    c.ok("agents.remove", json!({"id":conflict}));
    let director = c.ok("director.ensure", json!({}));
    assert_eq!(director["name"], "Demi");
    c.idle(director["id"].as_str().unwrap());
}

#[test]
fn configured_name_collision_on_restart_is_actionable_and_leaves_identity_intact() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = c.id("director.ensure", json!({}));
    c.idle(&director);
    let worker = c.id(
        "agents.spawn",
        json!({"role":"worker","name":"Demi","cwd":w.path("work")}),
    );
    c.idle(&worker);
    name_config(&w, Some("Demi"));
    w.kill_daemon();
    let before = persisted_director_state(&w);
    let error = refused_startup(&w);
    assert_eq!(
        error.trim(),
        format!(
            "demi: director.name \"Demi\" is already used by agent {worker}; choose another name or remove that agent first"
        )
    );
    assert_eq!(persisted_director_state(&w), before);
    // Recover by choosing another name; no row/session was replaced or replayed.
    name_config(&w, Some("Envoy"));
    w.start();
    c = w.client();
    assert_eq!(c.row(&director)["name"], "Envoy");
    assert_eq!(c.row(&director)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.row(&worker)["name"], "Demi");
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "interrupted");
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM agents")[0][0], 2);
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM launches")[0][0], 2);
}

#[test]
fn ambiguous_legacy_primary_on_restart_refuses_to_guess_and_leaves_db_unchanged() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = c.id("director.ensure", json!({}));
    c.idle(&director);
    let other = c.id(
        "agents.spawn",
        json!({"role":"worker","name":"other","cwd":w.path("work")}),
    );
    c.idle(&other);
    w.kill_daemon();
    // Reproduce an ambiguous legacy DB without a pinned primary identity.
    sql(&w, "DELETE FROM meta WHERE key = 'primary_director_id'");
    sql(
        &w,
        &format!("UPDATE agents SET role = '\"director\"', depth = 0 WHERE id = '{other}'"),
    );
    name_config(&w, Some("Demi"));
    let before = persisted_director_state(&w);
    let error = refused_startup(&w);
    assert_eq!(
        error.trim(),
        "demi: multiple root directors exist without a primary identity; refusing to choose one"
    );
    assert_eq!(persisted_director_state(&w), before);
}
