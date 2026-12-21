//! Regular-role coordination for a New project, through the real daemon RPC.
use demi_protocol::daemon::method::*;
use demi_protocol::{envelope::format_agent_message, ids::AgentId};
use serde_json::{Value, json};

use crate::common::{BIN, Client, World, ensure_director, pi_text_exchange, sql, wait};

fn canonical(path: &Value) -> std::path::PathBuf {
    std::fs::canonicalize(path.as_str().unwrap()).unwrap()
}

fn send(target: &str, body: &str) -> Value {
    json!({"id": target, "text": body})
}

fn assert_message(owner: &mut Client, recipient: &str, sender: &Value, body: &str) {
    let wire = format_agent_message(
        sender["name"].as_str().unwrap(),
        &AgentId(sender["id"].as_str().unwrap().to_owned()),
        body,
    );
    assert!(
        wait(|| owner.transcript(recipient)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                let update = &entry["update"];
                update["sessionUpdate"] == "user_message_chunk"
                    && update["content"]["text"] == wire
                    && update["_meta"]["demi"]["origin"] == "agent"
            })),
        "{recipient} never recorded attributed input {wire:?}"
    );
    owner.idle(recipient);
}

#[test]
fn workspace_free_attach_uses_the_same_scratch_and_ordinary_writer_lease() {
    let mut world = World::sandbox();
    let pi = world.path("attach-pi.sh");
    let zmx = world.path("attach-zmx.sh");
    std::fs::write(
        &pi,
        r#"bin=$1; shift
if [ "$1" = --mode ] && [ "$2" = rpc ]; then
    exec "$bin" scripted-pi "$@"
fi
[ -z "${DEMI_HEADLESS+x}${DEMI_LIGHTWEIGHT_LEAD:+x}" ] || exit 92
printf '%s\n' "$PWD" "$@" > "$HOME/interactive-launch"
"#,
    )
    .unwrap();
    std::fs::write(
        &zmx,
        r#"case "$1" in
    list) exit 0;;
    attach) [ "$2" = --labels ] || exit 93; shift 4; exec "$@";;
    *) exit 94;;
esac
"#,
    )
    .unwrap();
    world.extra_env.extend([
        (
            "DEMI_PI_COMMAND".into(),
            json!(["/bin/sh", pi, BIN]).to_string(),
        ),
        (
            "DEMI_ZMX_COMMAND".into(),
            json!(["/bin/sh", zmx]).to_string(),
        ),
    ]);
    world.expect_prompt("Attach to this project", "Ready to attach.");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let created = owner.ok(
        PROJECT_CREATE,
        json!({"directorId":director,
        "operationId":"01M9TH7A28JVDZ30P89K9R0005","text":"Attach to this project"}),
    );
    let lead = created["leadId"].as_str().unwrap();
    let initial = owner.idle(lead);
    let attached = owner.ok(ATTACH_BEGIN, json!({"id":lead}));
    assert!(attached["leaseId"].is_string());
    assert_eq!(attached["cwd"], initial["cwd"]);
    world.assert_script_exit(lead, 1);
    let launch = std::fs::read_to_string(world.path("home/interactive-launch")).unwrap();
    assert_eq!(
        std::fs::canonicalize(launch.lines().next().unwrap()).unwrap(),
        canonical(&initial["cwd"])
    );
    assert!(!launch.contains("--mode\nrpc"));
    let headless: Value = serde_json::from_slice(
        &std::fs::read(world.agent_dir(lead).join("launch.1.json")).unwrap(),
    )
    .unwrap();
    let session = headless["argv"]
        .as_array()
        .unwrap()
        .windows(2)
        .find(|pair| pair[0] == "--session")
        .unwrap()[1]
        .as_str()
        .unwrap();
    let args: Vec<_> = launch.lines().collect();
    assert!(
        args.windows(2).any(|pair| pair == ["--session", session]),
        "{launch}"
    );
    assert_eq!(sql(&world, "SELECT COUNT(*) FROM workspaces"), json!([[0]]));
    assert_eq!(
        owner.row(lead)["projectAuthority"],
        initial["projectAuthority"]
    );
}

#[test]
fn workspace_free_lead_reaches_parent_and_descendants_using_regular_policy() {
    const OPENING: &str = "Plan one export";
    const PARENT_NOTE: &str = "Record the export decision in General.";
    const DEEP_NOTE: &str = "Check delimiter options only.";
    const CREATION: &str = "01M9TH7A28JVDZ30P89K9R0001";
    const HANDBACK: &str = "01M9TH7A28JVDZ30P89K9R0002";
    const TAKE: &str = "01M9TH7A28JVDZ30P89K9R0003";
    const FINAL_HANDBACK: &str = "01M9TH7A28JVDZ30P89K9R0004";
    let mut world = World::sandbox();
    world.expect_prompt(OPENING, "Planning complete.");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let peer = owner.id(DIRECTOR_CREATE, json!({"name":"A different director"}));
    owner.idle(&peer);
    let mut parent = world.agent_client(&director);
    let regular = parent.id(
        AGENTS_SPAWN,
        json!({"role":"worker","name":"Regular worker","cwd":world.path("work")}),
    );
    let comparison = owner.idle(&regular);
    let comparison_note = "Ordinary worker can also reach General.";
    let wire = format_agent_message("Regular worker", &AgentId(regular.clone()), comparison_note);
    world.expect_case(
        "director",
        vec![pi_text_exchange(&wire, "Ordinary note read.")],
    );
    assert_eq!(
        world
            .agent_client(&regular)
            .ok(AGENTS_SEND, send(&director, comparison_note)),
        "sent"
    );
    assert_message(&mut owner, &director, &comparison, comparison_note);

    let receipt = owner.ok(
        PROJECT_CREATE,
        json!({"directorId":director,"operationId":CREATION,"text":OPENING}),
    );
    let lead = receipt["leadId"].as_str().unwrap();
    let lead_row = owner.idle(lead);
    let scratch = &lead_row["cwd"];
    assert_ne!(scratch, &owner.row(&director)["cwd"]);
    assert!(lead_row["workspaceId"].is_null());
    assert!(lead_row["projectRepository"].is_null());
    let mut bridge = world.agent_client(lead);
    assert_eq!(bridge.row(&director)["id"], director);
    assert_eq!(
        bridge
            .request(AGENTS_SEND, send(&director, PARENT_NOTE))
            .unwrap_err()["noEffect"],
        "refused"
    );
    assert_eq!(
        parent
            .request(AGENTS_SEND, send(lead, "Not the owner"))
            .unwrap_err()["noEffect"],
        "refused"
    );

    // An isolated checkout cannot be inferred from either private project
    // scratch or General's cwd. Explicitly sharing project scratch, like
    // sharing an ordinary directory, is *not* JJ workspace membership.
    for cwd in [scratch.clone(), owner.row(&director)["cwd"].clone()] {
        assert!(
            bridge
                .request(
                    AGENTS_SPAWN,
                    json!({"role":"worker","cwd":cwd,
            "workspace":{"kind":"isolated","base":"main"}})
                )
                .is_err()
        );
    }
    let child = bridge.id(
        AGENTS_SPAWN,
        json!({"role":"worker","name":"Scratch child","cwd":scratch,
        "workspace":{"kind":"shared"}}),
    );
    let child_row = owner.idle(&child);
    assert_eq!(canonical(&child_row["cwd"]), canonical(scratch));
    let leaf = world.agent_client(&child).id(
        AGENTS_SPAWN,
        json!({"role":"worker","name":"Nested scratch child","cwd":scratch}),
    );
    assert!(owner.idle(&leaf)["workspaceId"].is_null());
    assert!(child_row["workspaceId"].is_null());
    assert_eq!(sql(&world, "SELECT COUNT(*) FROM workspaces"), json!([[0]]));
    assert_eq!(bridge.row(&leaf)["parentId"], child);
    let wire = format_agent_message(OPENING, &AgentId(lead.to_owned()), DEEP_NOTE);
    // Register the lead's actual wait before allowing settlement. Starting
    // a poll after Idle races the ordinary push to the immediate parent.
    let gate = world.pi_gate("deep result");
    let mut exchange = pi_text_exchange(&wire, "Options checked.");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    world.expect_case("worker", vec![exchange]);
    assert_eq!(bridge.ok(AGENTS_SEND, send(&leaf, DEEP_NOTE)), "sent");
    let release = gate.wait_for_peer();
    let mut waiting = world.agent_client(lead);
    let ids = json!({"ids":[leaf],"timeoutMs":12000});
    let wait = std::thread::spawn(move || waiting.ok(AGENTS_WAIT, ids));
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert!(!wait.is_finished());
    release.release();
    assert_eq!(wait.join().unwrap()["deliveries"][0]["workerId"], leaf);
    assert_message(&mut owner, &leaf, &lead_row, DEEP_NOTE);
    assert!(
        bridge
            .request(
                PROJECT_TAKE_QUIET,
                json!({"leadId":lead,"directorId":director,
        "expectedRevision":1,"operationId":TAKE})
            )
            .is_err()
    );

    for (method, revision, operation, handler) in [
        (PROJECT_HANDBACK_QUIET, 1, HANDBACK, "director"),
        (PROJECT_TAKE_QUIET, 2, TAKE, "owner"),
        (PROJECT_HANDBACK_QUIET, 3, FINAL_HANDBACK, "director"),
    ] {
        let movement = owner.ok(
            method,
            json!({"leadId":lead,"directorId":director,
            "expectedRevision":revision,"operationId":operation}),
        );
        assert_eq!(movement["disposition"]["status"], "applied", "{movement}");
        assert_eq!(movement["authority"]["handler"], handler);
        assert_eq!(movement["authority"]["revision"], revision + 1);
        if handler == "owner" {
            assert_eq!(
                bridge
                    .request(AGENTS_SEND, send(&director, PARENT_NOTE))
                    .unwrap_err()["noEffect"],
                "refused"
            );
        }
    }
    // Test reachability with the director handling: under a hold the earlier
    // coordination check can refuse before ordinary target authorization.
    for (target, explanation) in [
        (lead, "itself"),
        (regular.as_str(), "outside your reach"),
        (peer.as_str(), "outside your reach"),
    ] {
        let refusal = bridge
            .request(AGENTS_SEND, send(target, "Unauthorized message"))
            .unwrap_err();
        assert!(
            refusal["message"].as_str().unwrap().contains(explanation),
            "{refusal}"
        );
    }
    assert!(bridge.request(AGENTS_GET, json!({"id":peer})).is_err());

    // Restart preserves the exact direct edge and the handler. It does not
    // replay the opening or a refused message, or choose a new workspace.
    world.restart();
    let mut owner = world.client();
    let restored = owner.row(lead);
    assert_eq!(restored["projectAuthority"]["handler"], "director");
    assert_eq!(restored["projectAuthority"]["revision"], 4);
    assert_eq!(restored["parentId"], director);
    assert_eq!(&restored["cwd"], scratch);
    assert!(restored["workspaceId"].is_null());
    assert_eq!(
        owner.ok(
            PROJECT_CREATE_STATUS,
            json!({"directorId":director,"operationId":CREATION})
        ),
        receipt
    );
    assert!(!world.agent_dir(lead).join("events.2.log").exists());

    let wire = format_agent_message(OPENING, &AgentId(lead.to_owned()), PARENT_NOTE);
    world.expect_case(
        "director",
        vec![pi_text_exchange(&wire, "Export note read.")],
    );
    let mut bridge = world.agent_client(lead);
    assert_eq!(
        bridge.ok(AGENTS_SEND, send(&director, PARENT_NOTE)),
        "relaunched"
    );
    assert_message(&mut owner, &director, &lead_row, PARENT_NOTE);
    assert!(!world.agent_dir(lead).join("events.2.log").exists());
}
