use super::*;

#[test]
fn director_create_seeds_a_peer_and_leaves_no_read_control_or_delivery_edge() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let primary = ensure_director(&mut owner);
    let mut from_primary = w.agent_client(&primary);
    let seed = "Handle the catalog feature in this conversation";
    let rendered_seed = format!(
        "Director-provided starting task for this independent thread (not an owner message):\n\n{seed}"
    );
    let seed_gate = routing_gate(&w, "director", &rendered_seed, "Catalog plan ready");
    let peer = from_primary.id("director.create", json!({"name":"catalog", "task":seed}));
    seed_gate.wait_for_peer().release();
    owner.idle(&peer);

    let primary_row = owner.row(&primary);
    let peer_row = owner.row(&peer);
    assert_eq!(peer_row["role"], "director");
    assert_eq!(peer_row["parentId"], Value::Null);
    assert_eq!(peer_row["depth"], 0);
    assert_ne!(peer_row["cwd"], primary_row["cwd"]);
    assert_eq!(owner.id("director.ensure", json!({})), primary);
    assert_eq!(
        owner.ok("agents.resolve", json!({"agent":"catalog"}))["id"],
        peer
    );
    assert_eq!(
        owner.ok("agents.result", json!({"id":peer}))["text"],
        "Catalog plan ready"
    );
    let seed_message = owner.transcript(&peer)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["update"])
        .find(|update| update["sessionUpdate"] == "user_message_chunk")
        .unwrap()
        .clone();
    assert_eq!(seed_message["_meta"]["demi"]["origin"], "director");
    assert_eq!(seed_message["content"]["text"], rendered_seed);
    assert!(
        from_primary
            .request(
                "director.create",
                json!({"name":"rogue","parentId":primary})
            )
            .is_err()
    );

    let mut from_peer = w.agent_client(&peer);
    let reply_gate = routing_gate(&w, "worker", "implement catalog", "catalog implemented");
    let child = from_peer.spawn_named(&w.path("work"), "implement catalog", "catalog-child");
    owner.working(&child);
    let forged = from_peer.id(
        "agents.spawn",
        json!({"role":"worker","name":"cannot-reparent",
        "parentId":primary,"cwd":w.path("work")}),
    );
    assert_eq!(owner.idle(&forged)["parentId"], peer);

    assert_eq!(
        from_primary
            .ok("agents.list", json!({}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for (method, params) in [
        ("agents.resolve", json!({"agent":"catalog"})),
        ("agents.get", json!({"id":child})),
        ("agents.result", json!({"id":peer})),
        ("agents.send", json!({"id":peer,"text":"forbidden"})),
        ("agents.wait", json!({"ids":[child],"timeoutMs":0})),
        ("agents.stop", json!({"id":child,"mode":"kill"})),
        ("agents.interrupt", json!({"id":peer})),
        ("agents.resume", json!({"id":peer})),
        ("agents.remove", json!({"id":peer})),
        ("agents.configure", json!({"id":peer,"thinking":"low"})),
        ("attach.begin", json!({"id":peer,"force":true})),
        ("transcript.get", json!({"id":peer})),
        ("events.subscribe", json!({"ids":[peer]})),
        ("boards.threads", json!({"parentId":peer})),
        ("requests.list", json!({"agentId":child})),
        ("director.ensure", json!({})),
        ("director.new", json!({})),
    ] {
        let e = from_primary.request(method, params).expect_err(method);
        assert_eq!(e["code"], 1, "{method}: {e}");
    }
    let mut from_child = w.agent_client(&child);
    assert_eq!(
        from_child
            .request("director.create", json!({"name":"forbidden"}))
            .unwrap_err()["code"],
        1
    );
    assert_eq!(
        from_child
            .request("agents.result", json!({"id":primary}))
            .unwrap_err()["code"],
        1
    );
    assert_eq!(
        from_child.ok("agents.get", json!({"id":peer}))["row"]["id"],
        peer
    );

    routing_result(
        &w,
        "director",
        &child,
        "catalog-child",
        1,
        "catalog implemented",
        "Peer received its worker result",
    );
    reply_gate.release();
    assert!(wait(|| owner
        .messages(&peer)
        .iter()
        .any(|(_, t)| t == "Peer received its worker result")));
    assert_eq!(
        from_primary.ok("agents.wait", json!({"timeoutMs":200}))["deliveries"],
        json!([])
    );
    assert!(
        owner.messages(&primary).is_empty(),
        "a peer launch/result must not start a primary turn"
    );
    assert_eq!(
        owner.ok("agents.result", json!({"id":primary})),
        Value::Null
    );
    owner.idle(&peer);
    let (asker, request) = routing_question(&w, &mut owner, &peer, "red");
    let id = &request["id"];
    assert!(wait(|| request_pushes(&mut owner, &peer)
        .iter()
        .any(|text| text.contains(id.as_str().unwrap()))));
    owner.idle(&peer);
    let answer =
        json!({"kind":"elicitation", "response":{"action":"accept", "content":{"answer":"red"}}});
    assert_eq!(from_primary.ok("requests.list", json!({})), json!([]));
    assert_eq!(
        from_primary
            .request(
                "requests.respond",
                json!({"requestId":id,"response":answer})
            )
            .unwrap_err()["code"],
        1
    );
    assert_eq!(owner.ok("requests.list", json!({}))[0]["id"], *id);
    from_peer.ok(
        "requests.respond",
        json!({"requestId":id,"response":answer}),
    );
    owner.idle(&asker);
    assert!(wait(|| owner
        .messages(&peer)
        .iter()
        .any(|(_, t)| t == "director got completed answer")));
    assert!(
        owner.messages(&primary).is_empty(),
        "a peer question or answer must not wake the primary"
    );
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));
}

#[test]
fn a_director_cannot_join_or_source_a_peers_managed_workspace() {
    let mut w = World::new();
    let repo = w.init_repo("peer-tree", "file", "base\n", true);
    w.start();
    let mut owner = w.client();
    let primary = ensure_director(&mut owner);
    let peer = owner.id("director.create", json!({"name":"review"}));
    owner.idle(&peer);
    let mut from_peer = w.agent_client(&peer);
    let lead = from_peer.id(
        "agents.spawn",
        json!({"name":"review-lead", "role":"worker", "cwd":repo,
        "workspace":{"kind":"isolated","base":"main"}}),
    );
    let lead = owner.idle(&lead);
    let mut from_primary = w.agent_client(&primary);
    let join = json!({"role":"worker","cwd":repo,
        "workspace":{"kind":"join","workspace_id":lead["workspaceId"]}});
    let source = json!({"role":"worker","cwd":lead["cwd"],
        "workspace":{"kind":"isolated","base":"@"}});
    for spec in [join.clone(), source] {
        let error = from_primary.request("agents.spawn", spec).unwrap_err();
        assert_eq!(error["code"], 1, "{error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("outside director"),
            "{error}"
        );
    }
    let joined = from_peer.id("agents.spawn", join);
    let joined = owner.idle(&joined);
    assert_eq!(joined["workspaceId"], lead["workspaceId"]);
    assert_eq!(joined["parentId"], peer);
}

#[test]
fn named_thread_identity_survives_restart_and_cli_new_replaces_only_primary() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let primary = ensure_director(&mut owner);
    assert!(
        w.ok(&["agent", "director", "add", "release"])
            .contains("independent director")
    );
    let peer = owner.ok("agents.resolve", json!({"agent":"release"}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    owner.idle(&peer);
    let mut from_peer = w.agent_client(&peer);
    let peer_child = from_peer.id(
        "agents.spawn",
        json!({"role":"worker","name":"release-child","cwd":w.path("work")}),
    );
    owner.idle(&peer_child);
    assert!(
        owner
            .request("director.create", json!({"name":"release"}))
            .is_err()
    );
    assert!(
        owner
            .request("director.create", json!({"name":"   "}))
            .is_err()
    );
    assert_eq!(
        owner.ok("agents.list", json!({})).as_array().unwrap().len(),
        3
    );

    w.restart();
    let mut owner = w.client();
    assert_eq!(owner.id("director.ensure", json!({})), primary);
    assert_eq!(owner.row(&peer)["lifecycle"]["state"], "interrupted");
    assert_eq!(owner.row(&peer_child)["parentId"], peer);
    let new_primary = owner.id("director.new", json!({}));
    assert_ne!(new_primary, primary);
    owner.idle(&new_primary);
    assert_eq!(owner.row(&peer)["name"], "release");
    assert_eq!(owner.row(&peer_child)["parentId"], peer);
    assert_eq!(owner.row(&peer)["lifecycle"]["state"], "interrupted");
    assert_eq!(owner.id("director.ensure", json!({})), new_primary);
    let launches = format!("SELECT COUNT(*) FROM launches WHERE agent_id='{peer}'");
    assert_eq!(sql(&w, &launches)[0][0], 1, "peer hasn't resumed by itself");
    owner.ok("agents.resume", json!({"id":peer}));
    owner.idle(&peer);
    assert_eq!(sql(&w, &launches)[0][0], 2);
    assert!(owner.messages(&peer).is_empty());
    owner.ok("agents.stop", json!({"id":peer,"mode":"kill"}));
    assert!(
        owner.request("agents.remove", json!({"id":peer})).is_err(),
        "children prevent removal"
    );
    owner.ok("agents.remove", json!({"id":peer_child}));
    owner.ok("agents.remove", json!({"id":peer}));
    assert!(
        owner
            .request("agents.resolve", json!({"agent":"release"}))
            .is_err()
    );
    assert_eq!(owner.id("director.ensure", json!({})), new_primary);
}
