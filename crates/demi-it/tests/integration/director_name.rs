use super::*;

fn name_config(w: &World, name: Option<&str>) {
    let path = w.path("home/config/demi/config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        name.map_or_else(String::new, |name| format!("[director]\nname = '{name}'\n")),
    )
    .unwrap();
}

fn persisted_director_state(w: &World) -> Vec<Value> {
    [
        "agents",
        "admissions",
        "launches",
        "requests",
        "request_routes",
        "deliveries",
    ]
    .into_iter()
    .map(|table| sql(w, &format!("SELECT * FROM {table} ORDER BY rowid")))
    .collect()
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
    c.ok(
        "agents.send",
        json!({"id":id,"text":fake(json!({"reply":"original history"}))}),
    );
    assert!(wait(|| c.messages(&id).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text == "original history")));
    c.idle(&id);
    let original_session = sql(
        &w,
        &format!("SELECT session_ref FROM agents WHERE id='{id}'"),
    );
    let mut director = w.agent_client(&id);
    let child = director.spawn(&w.path("work"), "worker task");
    c.idle(&child);
    // Await the director's result-push reply, not just an idle row that can
    // precede the queued turn's agent_start.
    assert!(wait(|| c
        .messages(&id)
        .iter()
        .any(|(kind, text)| kind == "agent_message_chunk"
            && text.contains(&child)
            && text.contains("turn=\"1\""))));
    c.idle(&id);
    let launches = sql(&w, "SELECT COUNT(*) FROM launches");
    name_config(&w, Some("Demi"));
    assert_eq!(
        c.ok("director.ensure", json!({}))["name"],
        "director",
        "not live-reloaded with limits"
    );
    w.kill_daemon();
    w.start();
    c = w.client();
    // The metadata is renamed at startup, even before a TUI calls ensure.
    assert_eq!(c.row(&id)["name"], "Demi");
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
    let out = show.args(["show", "Demi"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("original history"));
    let mut director = w.agent_client(&id);
    director.ok(
        "agents.send",
        json!({"id":child,"text":"named director message"}),
    );
    assert!(wait(|| c.messages(&child).iter().any(|(kind, text)| kind
        == "user_message_chunk"
        && text.contains("from=\"Demi\""))));
    assert!(wait(|| c.messages(&child).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text.contains("named director message"))));
    c.idle(&child);
    assert!(wait(|| c
        .messages(&id)
        .iter()
        .any(|(kind, text)| kind == "agent_message_chunk"
            && text.contains(&child)
            && text.contains("turn=\"2\""))));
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
    c.idle(&next_id);
    assert_eq!(c.ok("director.new", json!({}))["name"], "director");
}

#[test]
fn configured_name_applies_to_first_session_and_collisions_refuse_without_renaming_workers() {
    let mut w = World::new();
    name_config(&w, Some("Demi"));
    w.start();
    let mut c = w.client();
    let conflict = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"name":"Demi","task":"worker owns name"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&conflict);
    let error = c.call("director.ensure", json!({})).unwrap_err();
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
    let director = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&director);
    let worker = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"name":"Demi","task":"owns name"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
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
    assert_eq!(c.row(&worker)["name"], "Demi");
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM agents")[0][0], 2);
}

#[test]
fn configured_name_ambiguity_on_restart_surfaces_a_domain_error_and_leaves_db_unchanged() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&director);
    let other = c.ok(
        "agents.spawn",
        json!({"role":"worker", "cwd":w.path("work"), "name":"other", "task":"other session"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&other);
    w.kill_daemon();
    // Reproduce an ambiguous persisted registry; the public spawn API rightly
    // refuses creating a second global director.
    sql(
        &w,
        &format!("UPDATE agents SET role = '\"director\"' WHERE id = '{other}'"),
    );
    name_config(&w, Some("Demi"));
    let before = persisted_director_state(&w);
    let error = refused_startup(&w);
    assert_eq!(
        error.trim(),
        "demi: director.name: multiple global directors exist; refusing to rename an ambiguous director"
    );
    assert_eq!(persisted_director_state(&w), before);
}
