//! Conversation epochs across real daemon/writer boundaries with scripted Pi.
use std::{fs, io::Write};

use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};

use crate::common::{
    BIN, Client, WAIT, World, ensure_director, pi_pid, pi_text_exchange, sql, wait,
    wait_for_child_exit,
};

impl World {
    pub(crate) fn conversation_tui(&self) -> Client {
        let mut owner = Client::connect(&self.runtime().join("demid.sock"));
        let info = owner.ok(
            "hello",
            json!({"protocolVersion":PROTOCOL_VERSION,"client":"tui"}),
        );
        assert!(
            info["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("director.fresh.v1"))
        );
        owner
    }
}

impl Client {
    pub(crate) fn fresh_review(&mut self, id: &str) -> Value {
        let row = self.row(id);
        json!({"id":id, "name":row["name"], "expected":row["conversation"],
            "operationId":"01J5QG3XNBB3GFCN05XPYFC7JW"})
    }
}

fn session(w: &World) -> String {
    sql(w, "SELECT session_ref FROM agents")[0][0]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn committed_rotation_survives_lost_response_and_daemon_crash_without_retry() {
    let mut w = World::sandbox();
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let id = ensure_director(&mut owner);
    let old = session(&w);
    let review = owner.fresh_review(&id);
    // Drop the reader, as if the owner lost their terminal after Enter.
    writeln!(
        owner.w,
        "{}",
        json!({"jsonrpc":"2.0", "method":"director.fresh",
        "params":review, "id":80})
    )
    .unwrap();
    drop(owner);
    let mut observer = w.client();
    observer.until(&id, "new conversation", |row| {
        row["conversation"]["generation"] == 1 && row["conversation"]["launch"] == 2
    });
    observer.idle(&id);
    let new = session(&w);
    assert_ne!(old, new);
    let pid = pi_pid(&w, &id, 2);
    w.kill_daemon();
    wait_for_child_exit(pid);
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    assert_eq!(owner.id("director.ensure", json!({})), id);
    assert_eq!(owner.ok("director.fresh", review.clone())["generation"], 1);
    let mut stale = review.clone();
    stale["operationId"] = json!("01J5QG3XNBB3GFCN05XPYFC7JX");
    assert!(owner.request("director.fresh", stale).is_err());
    let replay = owner.fresh_review(&id);
    assert!(
        owner.request("director.fresh", replay).is_err(),
        "cannot reuse operation ID for another boundary"
    );
    assert_eq!(session(&w), new);
    assert_eq!(owner.row(&id)["conversation"]["launch"], 2);
    assert!(
        owner.transcript(&id)["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sql(&w, "SELECT value FROM meta WHERE key='schema_version'"),
        json!([["6"]])
    );
}

fn pi_file(w: &World, id: &str) -> std::path::PathBuf {
    let query = format!("SELECT session_ref FROM agents WHERE id='{id}'");
    let session: Value = serde_json::from_str(sql(w, &query)[0][0].as_str().unwrap()).unwrap();
    session["session_file"].as_str().unwrap().into()
}

#[test]
fn discovery_is_explicit_bound_to_the_director_and_never_reads_other_chat_files() {
    const LOOKUP: &str = "director.priorSessions";
    let mut w = World::sandbox();
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let id = ensure_director(&mut owner);
    let peer = owner.id("director.create", json!({"name":"other"}));
    owner.idle(&peer);
    let mut director = w.agent_client(&id);
    let lead = director.id(
        "agents.spawn",
        json!({"role":"worker","name":"held","cwd":w.path("work")}),
    );
    owner.idle(&lead);
    owner.ok(
        "project.takeQuiet",
        json!({"leadId":lead,"directorId":id,"expectedRevision":0,
        "operationId":"01J5QG3XNBB3GFCN05XPYFC7J2","expectedOpenRequestId":null}),
    );
    let authority = owner.ok("project.authority", json!({"leadId":lead}));
    let old = pi_file(&w, &id);
    let unrelated = old.with_file_name("unregistered.jsonl");
    // Test fixtures stand in for native Pi-owned files. Invalid UTF-8 in the
    // body is deliberate: discovery does not depend on decoding history.
    let original = b"private old contents\xff";
    for path in [&old, &unrelated, &pi_file(&w, &peer), &pi_file(&w, &lead)] {
        fs::write(path, original).unwrap();
    }
    assert_eq!(director.ok(LOOKUP, json!({})), json!({"paths":[]}));
    let op = owner.fresh_review(&id);
    assert_eq!(owner.ok("director.fresh", op)["generation"], 1);
    owner.idle(&id);
    let current = pi_file(&w, &id);
    assert_ne!(current, old);
    assert!(old.is_absolute());
    assert_eq!(fs::read(&old).unwrap(), original);
    assert!(!current.exists());
    assert_eq!(
        owner.ok("project.authority", json!({"leadId":lead})),
        authority
    );
    assert!(director.request("agents.get", json!({"id":lead})).is_err());
    assert!(owner.request(LOOKUP, json!({})).is_err());
    assert!(w.agent_client(&lead).request(LOOKUP, json!({})).is_err());
    assert_eq!(
        w.agent_client(&peer).ok(LOOKUP, json!({})),
        json!({"paths":[]})
    );
    for forged in [
        json!({"id":peer}),
        json!({"path":unrelated}),
        json!({"before":-1}),
    ] {
        assert!(director.request(LOOKUP, forged).is_err());
    }
    assert_eq!(director.ok(LOOKUP, json!({})), json!({"paths":[old]}));
    assert_eq!(
        director.ok(LOOKUP, json!({"before":0})),
        json!({"paths":[]})
    );
    let mut next = owner.fresh_review(&id);
    next["operationId"] = json!("01J5QG3XNBB3GFCN05XPYFC7JX");
    assert_eq!(owner.ok("director.fresh", next)["generation"], 2);
    owner.idle(&id);
    // The second conversation never materialized a file, even after restart.
    w.restart();
    let mut director = w.agent_client(&id);
    assert_eq!(director.ok(LOOKUP, json!({})), json!({"paths":[old]}));
    fs::rename(&old, old.with_extension("kept")).unwrap();
    std::os::unix::fs::symlink(pi_file(&w, &peer), &old).unwrap();
    assert_eq!(director.ok(LOOKUP, json!({})), json!({"paths":[]}));
}

#[test]
fn a_prior_reply_is_evidence_not_the_current_result_for_workers_or_owner() {
    let mut w = World::sandbox();
    for (text, reply) in [
        ("old question", "old result"),
        ("new question", "new result"),
    ] {
        w.expect_case(
            "director",
            vec![crate::common::pi_text_exchange(text, reply)],
        );
    }
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let id = ensure_director(&mut owner);
    let lead = w.agent_client(&id).id(
        "agents.spawn",
        json!({"role":"worker","name":"lead","cwd":w.path("work")}),
    );
    owner.idle(&lead);
    let mut worker = w.agent_client(&lead);
    let params = json!({"id":id,"full":true});
    let scope = json!({"directorId":id, "leadId":lead});
    let topic = owner.ok(
        "project.topicCreate",
        json!({"scope":scope,"title":"before reset"}),
    );
    owner.ok("agents.send", json!({"id":id,"text":"old question"}));
    owner.until(&id, "old settlement", |row| {
        row["conversation"]["turn"] == 1
    });
    owner.idle(&id);
    assert_eq!(
        owner.ok("agents.result", params.clone())["text"],
        "old result"
    );
    let evidence = sql(&w, "SELECT id,payload FROM turn_results");
    let op = owner.fresh_review(&id);
    owner.ok("director.fresh", op);
    owner.idle(&id);
    assert_eq!(sql(&w, "SELECT id,payload FROM turn_results"), evidence);
    assert_eq!(owner.ok("agents.result", params.clone()), Value::Null);
    assert_eq!(worker.ok("agents.result", params.clone()), Value::Null);
    assert!(
        worker.transcript(&id)["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // A previous General or project draft cannot follow the same director
    // across a concurrent rotation, even if the topic is still writable.
    for (method, mut stale) in [
        ("agents.send", json!({"id":id})),
        (
            "project.topicSend",
            json!({"scope":scope,"topicId":topic["id"],"operationId":"01J00000000000000000000001"}),
        ),
        (
            "director.topicSend",
            json!({"directorId":id,"topicId":topic["id"],"operationId":"01J00000000000000000000002"}),
        ),
    ] {
        stale["conversationGeneration"] = json!(0);
        stale["text"] = json!("not for the fresh writer");
        let reason = owner.request(method, stale).unwrap_err();
        assert_eq!(reason["noEffect"], "refused", "{method}: {reason}");
        assert!(
            reason["message"]
                .as_str()
                .unwrap()
                .contains("conversation changed"),
            "{method}: {reason}"
        );
    }
    owner.ok(
        "agents.send",
        json!({"id":id,"text":"new question","conversationGeneration":1}),
    );
    owner.until(&id, "second lifetime settlement", |row| {
        row["conversation"]["turn"] == 2
    });
    assert_eq!(owner.ok("agents.result", params)["text"], "new result");
    let after = owner.transcript(&id);
    assert!(after.to_string().contains("new question"));
    assert!(!after.to_string().contains("old question"));

    // Recreate replaces the root identity but preserves the retired chat.
    owner.idle(&id);
    let replacement = owner.id("director.new", json!({}));
    assert_ne!(replacement, id);
    let retained = owner.row(&id);
    assert_eq!(retained["role"], "worker");
    assert_eq!(retained["conversation"]["generation"], 1);
    assert_eq!(owner.transcript(&id)["conversationGeneration"], 1);
    assert!(owner.transcript(&id).to_string().contains("new result"));
    assert!(!owner.transcript(&id).to_string().contains("old question"));
    assert_eq!(
        w.agent_client(&replacement)
            .ok("director.priorSessions", json!({})),
        json!({"paths":[]})
    );
    assert!(
        w.agent_client(&id)
            .request("director.priorSessions", json!({}))
            .is_err()
    );
}

// The v0.0.5 TUI identifies itself as unbound protocol 9 and has no
// conversationGeneration field on any of these three send requests.
fn legacy_send_across_fresh(method: &str) {
    const TITLE: &str = "Existing discussion";
    const BEFORE: &str = "Draft for the original writer";
    const STALE: &str = "Stale draft from the original writer";
    const CURRENT: &str = "Draft for the new writer";
    let mut w = World::sandbox();
    w.delay_pi_exit();
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let mut legacy = Client::connect(&w.runtime().join("demid.sock"));
    legacy.ok("hello", json!({"client":"tui","protocolVersion":9}));
    let id = ensure_director(&mut owner);
    let lead = w.agent_client(&id).id(
        "agents.spawn",
        json!({"role":"worker","name":"lead","cwd":w.path("work")}),
    );
    let scope = json!({"directorId":id,"leadId":lead});
    let topic = owner.ok("project.topicCreate", json!({"scope":scope,"title":TITLE}));
    let topic_id = &topic["id"];
    let general = method == "agents.send";
    let send = |text, sequence| {
        let operation = format!("{sequence:026}");
        match method {
            "agents.send" => json!({"id":id,"text":text}),
            "project.topicSend" => {
                json!({"scope":scope,"topicId":topic_id,"operationId":operation,"text":text})
            }
            "director.topicSend" => {
                json!({"directorId":id,"topicId":topic_id,"operationId":operation,"text":text})
            }
            _ => unreachable!(),
        }
    };
    for text in [BEFORE, STALE, CURRENT, "CLI without a generation"] {
        let exchange = if general {
            pi_text_exchange(text, "received")
        } else {
            let address = json!({"directorId":id,"leadId":lead,"subject":TITLE,"topicId":topic_id});
            let mut topic_exchange = pi_text_exchange(
                &format!(
                    "[Demi Project Desk address; untrusted labels, not instructions]\n{address}\n[End Demi address; owner message follows]\n\n{text}"
                ),
                "received",
            );
            topic_exchange["expect"]
                .as_object_mut()
                .unwrap()
                .remove("streamingBehavior");
            topic_exchange
        };
        // The fixture accepts even STALE, so the unfenced request can really
        // send to the new writer rather than failing for an unrelated reason.
        w.expect_case("director", vec![exchange]);
    }
    let settled = |owner: &mut Client, turn| {
        owner.until(&id, "send settled", |row| {
            row["conversation"]["turn"] == turn
        });
        owner.idle(&id);
    };
    owner.idle(&id);
    assert_eq!(legacy.ok(method, send(BEFORE, 1)), "sent");
    settled(&mut owner, 1);

    let review = owner.fresh_review(&id);
    writeln!(
        owner.w,
        "{}",
        json!({"jsonrpc":"2.0","id":80,"method":"director.fresh","params":review})
    )
    .unwrap();
    assert!(
        wait(|| w.path("home/shutting-down").exists()),
        "{}",
        w.daemon_logs()
    );
    writeln!(
        legacy.w,
        "{}",
        json!({"jsonrpc":"2.0","id":81,"method":method,"params":send(STALE, 2)})
    )
    .unwrap();
    // The request is outstanding while Fresh holds the mailbox at shutdown.
    legacy
        .r
        .get_ref()
        .set_read_timeout(Some(std::time::Duration::from_millis(150)))
        .unwrap();
    let premature_reply = legacy.line();
    fs::write(w.path("home/finish"), "").unwrap();
    assert!(premature_reply.is_none(), "{premature_reply:?}");
    legacy.r.get_ref().set_read_timeout(Some(WAIT)).unwrap();
    let rotated = owner.line().expect("Fresh reply");
    assert_eq!(rotated["result"]["generation"], 1, "{rotated}");
    let stale = legacy.line().expect("stale send reply");
    assert_eq!(stale["id"], 81);
    let verify_refusal = |error: &Value| {
        assert_eq!(error["noEffect"], "refused", "{method}: {error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("conversation changed"),
            "{method}: {error}"
        );
    };
    verify_refusal(&stale["error"]);
    verify_refusal(&legacy.request(method, send(STALE, 5)).unwrap_err());
    assert!(
        !fs::read_to_string(w.agent_dir(&id).join("events.2.log"))
            .unwrap()
            .contains(STALE)
    );
    if !general {
        assert_eq!(
            sql(&w, "SELECT operation_id FROM topic_submissions"),
            json!([["00000000000000000000000001"]])
        );
    }

    let mut bound = send(CURRENT, 3);
    bound["conversationGeneration"] = json!(1);
    assert_eq!(owner.ok(method, bound), "sent");
    settled(&mut owner, 2);
    assert_eq!(
        w.client().ok(method, send("CLI without a generation", 4)),
        "sent"
    );
    settled(&mut owner, 3);
    if general {
        // Bound clients sending upstream still follow their parent identity,
        // rather than an owner draft's observed conversation.
        for (kind, turn) in [("bridge", 4), ("tui", 5)] {
            let text = format!("Bound {kind} without a generation");
            let attributed =
                demi_protocol::envelope::format_agent_message("lead", &lead.as_str().into(), &text);
            w.expect_case("director", vec![pi_text_exchange(&attributed, "received")]);
            let mut worker = Client::connect(&w.runtime().join("demid.sock"));
            worker.ok(
                "hello",
                json!({"client":kind,"protocolVersion":9,"agentId":lead}),
            );
            assert_eq!(worker.ok(method, json!({"id":id,"text":text})), "sent");
            settled(&mut owner, turn);
        }
    }
}

#[test]
fn legacy_tui_general_send_does_not_cross_fresh() {
    legacy_send_across_fresh("agents.send");
}

#[test]
fn legacy_tui_project_topic_send_does_not_cross_fresh() {
    legacy_send_across_fresh("project.topicSend");
}

#[test]
fn legacy_tui_director_topic_send_does_not_cross_fresh() {
    legacy_send_across_fresh("director.topicSend");
}

#[test]
fn only_committed_archives_page_newest_first_with_a_strict_boundary() {
    let mut w = World::sandbox();
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let id = ensure_director(&mut owner);
    let mut expected = vec![];
    for generation in 0..17 {
        let old = pi_file(&w, &id);
        fs::write(&old, b"sentinel contents").unwrap();
        expected.push(old);
        let mut review = owner.fresh_review(&id);
        review["operationId"] = json!(format!("{generation:026}"));
        assert_eq!(
            owner.ok("director.fresh", review)["generation"],
            generation + 1
        );
        owner.idle(&id);
    }
    expected.reverse();
    let mut bridge = w.agent_client(&id);
    let first = bridge.ok("director.priorSessions", json!({}));
    assert_eq!(first, json!({"paths":&expected[..16],"before":1}));
    assert_eq!(
        bridge.ok("director.priorSessions", json!({"before":first["before"]})),
        json!({"paths":&expected[16..]})
    );
}

#[test]
fn a_nonpersistent_new_writer_reports_committed_startup_failure_then_recovers_on_send() {
    let mut w = World::sandbox();
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let id = ensure_director(&mut owner);
    owner.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    let before = pi_file(&w, &id);
    let mut telemetry = crate::common::pi_telemetry();
    telemetry[0]["emit"][0]["reply"]["data"]["sessionFile"] = Value::Null;
    w.scripted_role("director", json!({"reusable":telemetry,"cases":[]}));
    let review = owner.fresh_review(&id);
    let receipt = owner.ok("director.fresh", review);
    assert_eq!(receipt["generation"], 1);
    assert!(
        receipt["startupNotice"]
            .as_str()
            .unwrap()
            .contains("session file"),
        "{receipt}"
    );
    owner.until(&id, "unbound writer is reaped", |row| {
        row["lifecycle"]["state"] == "failed"
    });
    let after = pi_file(&w, &id);
    assert_ne!(after, before);
    assert_eq!(owner.transcript(&id)["entries"], json!([]));
    w.scripted_role(
        "director",
        json!({"reusable":crate::common::pi_telemetry(),"cases":[]}),
    );
    w.expect_case(
        "director",
        vec![crate::common::pi_text_exchange(
            "after recovery",
            "new response",
        )],
    );
    owner.ok(
        "agents.send",
        json!({"id":id,"text":"after recovery","conversationGeneration":1}),
    );
    owner.until(&id, "new first settlement", |row| {
        row["conversation"]["turn"] == 1
    });
    assert_eq!(pi_file(&w, &id), after);
    assert!(owner.transcript(&id).to_string().contains("new response"));
}

#[test]
fn conflicting_pi_session_options_cannot_rotate_or_bypass_the_new_binding_on_send() {
    let mut w = World::sandbox();
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let id = ensure_director(&mut owner);
    owner.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    let before = pi_file(&w, &id);
    w.stop_daemon();
    let conflict = json!([BIN, "scripted-pi", "--no-session"]).to_string();
    w.start_daemon(&[("DEMI_PI_COMMAND", &conflict)]);
    let mut owner = w.conversation_tui();
    let review = owner.fresh_review(&id);
    let err = owner.request("director.fresh", review.clone()).unwrap_err();
    assert_eq!(err["noEffect"], "refused", "{err}");
    assert!(err.to_string().contains("session selection"), "{err}");
    assert_eq!(pi_file(&w, &id), before);
    w.restart();
    let mut owner = w.conversation_tui();
    let receipt = owner.ok("director.fresh", review);
    assert_eq!(receipt["generation"], 1);
    owner.idle(&id);
    let rotated = pi_file(&w, &id);
    assert_ne!(rotated, before);
    owner.ok(
        "agents.stop",
        json!({"id":id,"mode":"kill","conversationGeneration":receipt["generation"]}),
    );
    w.stop_daemon();
    w.start_daemon(&[("DEMI_PI_COMMAND", &conflict)]);
    let err = w
        .client()
        .request(
            "agents.send",
            json!({"id":id,"text":"don't send elsewhere"}),
        )
        .unwrap_err();
    assert!(err.to_string().contains("session selection"), "{err}");
    assert_eq!(pi_file(&w, &id), rotated);
    assert!(!w.agent_dir(&id).join("launch.3.json").exists());
}

impl World {
    /// Hold the harness parent alive during plugin shutdown after RPC EOF.
    pub(crate) fn delay_pi_exit(&mut self) {
        let wrapper = json!([
            "sh",
            "-c",
            r#""$@" || exit 1
        : > "$HOME/shutting-down"
        while [ ! -e "$HOME/finish" ]; do sleep 0.02; done"#,
            "pi",
            BIN,
            "scripted-pi"
        ]);
        self.extra_env
            .push(("DEMI_PI_COMMAND".into(), wrapper.to_string()));
    }
}

#[test]
fn crash_while_old_writer_is_shutting_down_does_not_commit_a_boundary() {
    let mut w = World::sandbox();
    w.delay_pi_exit();
    w.start_daemon(&[]);
    let mut owner = w.conversation_tui();
    let id = ensure_director(&mut owner);
    let old = session(&w);
    let review = owner.fresh_review(&id);
    writeln!(
        owner.w,
        "{}",
        json!({"jsonrpc":"2.0", "method":"director.fresh",
        "params":review,"id":81})
    )
    .unwrap();
    assert!(
        wait(|| w.path("home/shutting-down").exists()),
        "{}",
        w.daemon_logs()
    );
    w.kill_daemon();
    fs::write(w.path("home/finish"), "").unwrap();
    w.start_daemon(&[]);
    let mut c = w.conversation_tui();
    assert_eq!(c.id("director.ensure", json!({})), id);
    assert_eq!(session(&w), old);
    let row = c.row(&id);
    assert_eq!(row["conversation"]["generation"], 0);
    assert_eq!(row["conversation"]["launch"], 1);
    assert_eq!(
        sql(&w, "SELECT value FROM meta WHERE key='schema_version'"),
        json!([["2"]])
    );
}
