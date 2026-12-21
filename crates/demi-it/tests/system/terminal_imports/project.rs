//! New project has no writer yet. Terminal bytes must stay with this draft
//! until Start admits exactly one opening to its new owner-held lead.

use super::*;
use crate::common::{Client, PiGateRelease};
use crate::fresh::{prompt_frames, submit_fresh_with_released_enter as enter};
use crate::lightweight::hold;
use crate::project_conversations::{director_exchange, project_witness, report_marker};
use demi_protocol::PROTOCOL_VERSION;

const NEW: &str = "New project";
const CHIP: &str = "1 file · Alt+d remove · drop.bin";
const CACHE: &str = "cache/demi/terminal-imports-v1";

fn open(world: &World, rows: u16, cols: u16, clipboard: bool) -> TuiPty {
    let mut tui = TuiPty::spawn(world, rows, cols, &[("TERM", "xterm-256color")]);
    negotiate(&mut tui, clipboard);
    tui.wait_for("General", WAIT, |t| addressed(t, "director"));
    new_project(&mut tui, "director");
    tui
}

fn new_project(tui: &mut TuiPty, root: &str) {
    tui.send(b" n");
    tui.wait_for(
        "empty opening editor under the selected director",
        WAIT,
        |t| t.shown(NEW) && t.shown(&format!("Under {root}")) && composer(t, "").is_some(),
    );
}

fn reservation(world: &World, directors: &[&str]) -> (String, PathBuf) {
    let root = world.path(CACHE);
    let files = cached_payloads(&root);
    let [copy] = files.as_slice() else {
        panic!("expected one private copy: {files:?}");
    };
    let lead = copy
        .strip_prefix(root)
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .to_str()
        .unwrap();
    assert!(!directors.contains(&lead), "director cache: {copy:?}");
    assert_eq!(world.rows().len(), directors.len(), "lead before Start");
    for id in directors {
        assert!(prompts(world, id).is_empty());
    }
    (lead.to_owned(), copy.clone())
}

fn opening(world: &World, director: &str, lead: &str, prompt: &str, excerpt: &str) -> Value {
    let mut owner = world.client();
    let row = owner.until(lead, "opening settled", |r| {
        r["lastSettledTurn"]["turn"] == 1
    });
    assert_eq!(row["parentId"], director);
    assert_eq!(row["projectAuthority"]["handler"], "owner");
    assert!(row["workspaceId"].is_null());
    let result = owner.ok("agents.result", json!({"id":lead}));
    assert_eq!(result["status"], "done");
    assert_eq!(
        result["ownerPrompt"], excerpt,
        "path leaked into attribution"
    );
    assert_eq!(
        prompt_frames(world, lead, 1),
        [json!({"type":"prompt","message":prompt})]
    );
    assert!(prompts(world, director).is_empty());
    row
}

#[test]
fn cancel_then_retry_file_only_drop_stays_with_one_draft_through_navigation_and_double_start() {
    let mut world = import_world(Terminal::Ssh);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let peer = owner.id("director.create", json!({"name":"Studio"}));
    owner.idle(&peer);
    let mut tui = open(&world, 28, 54, false);
    let offer = |tui: &mut TuiPty, id| {
        start_drop_at(tui, id, &hostname(&world), 54, NEW, "");
        let since = tui.output().len();
        uri_offer(tui, id, &world.path("absent/drop.bin"), true);
        await_frame(tui, since, &format!("t=r:i={id}:x=3:y=1"));
        file_chunk(tui, id);
        show(tui, &format!("Copying files · {} B", WIRE_BYTES.len()));
    };
    let old = arm(&mut tui, 0);
    offer(&mut tui, old);
    tui.key(b"\r");
    show(&mut tui, "not sent");
    let since = tui.output().len();
    tui.key(ESC);
    await_frame(&mut tui, since, &format!("t=r:i={old}:o=0"));
    show(&mut tui, "Copy canceled");
    assert!(wait(|| cached_payloads(&world.path(CACHE)).is_empty()));
    tui.key(b"i");
    let next = arm(&mut tui, since);
    assert_ne!(next, old);
    tui.send(osc(&format!("t=r:i={old}:x=3:y=1")).as_bytes()); // late EOF
    offer(&mut tui, next);
    assert!(!tui.shown("Alt+d"));
    tui.send(osc(&format!("t=r:i={next}:x=3:y=1")).as_bytes());
    await_frame(&mut tui, since, &format!("t=r:i={next}:o=1"));
    show(&mut tui, CHIP);

    // Neither General nor a different director's New project owns this file.
    for (from, key, to) in [("director", b'k', "Studio"), ("Studio", b'j', "director")] {
        tui.key(&[ESC, ESC].concat());
        tui.wait_for("General without a project file", WAIT, |t| {
            addressed(t, from) && !t.shown("Alt+d")
        });
        tui.key(b" g");
        show(&mut tui, "Directors · n new");
        tui.key(&[key, b'\r']);
        tui.wait_for(to, WAIT, |t| addressed(t, to));
        new_project(&mut tui, to);
        assert_eq!(tui.shown(CHIP), to == "director", "{}", tui.screen());
    }
    let (lead, copy) = reservation(&world, &[&director, &peer]);
    assert_eq!(fs::read(&copy).unwrap(), WIRE_BYTES);
    let prompt = attachment_prompt("", &copy);
    world.expect_case("worker", vec![idle_exchange(&prompt, REPLY)]);
    tui.send(b"\r\r");
    show(&mut tui, REPLY);
    let row = opening(&world, &director, &lead, &prompt, "Attached files");
    assert!(row["projectRepository"].is_null());
    assert!(tui.shown(&format!("To {}", row["name"].as_str().unwrap())));
    assert_eq!(world.rows().len(), 3);
    assert!(prompts(&world, &peer).is_empty());
    assert!(!tui.shown(CHIP));
    tui.quit();
}

/// For this first prompt no lead exists when the fake is scripted. Pin the
/// predicted identity, then check it against both real live bridge reads.
fn start_report(tui: &mut TuiPty, world: &World, director: &str, lead: &str, prompt: &str) {
    let authority = json!({"directorId":director,"leadId":lead,"revision":1,"handler":"owner"});
    let before = world.pi_gate("before the first project run");
    let after = world.pi_gate("after the first project manifest");
    let output = format!("Outcome: complete\n{REPLY}");
    let mut exchange = director_exchange(prompt, &output, Some(1));
    exchange["expect"]
        .as_object_mut()
        .unwrap()
        .remove("streamingBehavior");
    let records = exchange["emit"].as_array_mut().unwrap();
    // A project-compatible launcher cannot use the usual sh -c wrapper.
    // Emit the startup ready marker here, before the first preparation.
    records.insert(0, json!({"record":project_witness("ready", 0)}));
    records.insert(1, json!({"wait":before.path()}));
    let end = records
        .iter()
        .position(|e| e["record"]["type"] == "agent_end")
        .unwrap();
    records.insert(end + 1, json!({"wait":after.path()}));
    records.insert(end + 2, report_marker(world, &authority, 1, &output));
    world.expect_case("worker", vec![exchange]);
    enter(tui);
    let start = before.wait_for_peer();
    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok(
        "hello",
        json!({"client":"bridge","protocolVersion":PROTOCOL_VERSION,
        "agentId":lead,"panelLaunch":1,"bridgeCoordination":true}),
    );
    let mut check = || {
        assert_eq!(
            bridge.ok("bridge.reportCheck", json!({"launch":1})),
            json!({"eligible":true,"authority":authority})
        );
    };
    check();
    start.release();
    let finish = after.wait_for_peer();
    check();
    finish.release();
}

#[test]
fn image_and_literal_caption_retry_after_repo_refusal_and_retain_verified_updates() {
    const CAPTION: &str = "/tmp/sample Compare the image";
    let mut world = import_world(Terminal::Clipboard);
    let repo = world.init_repo("chosen", "base", "fixture\n", false);
    let nested = repo.join("not the root");
    fs::create_dir(&nested).unwrap();
    world.start_daemon(&[]);
    let director = ensure_director(&mut world.client());
    let mut tui = open(&world, 24, 120, true);
    paste_png(&mut tui, "");
    tui.send(b"/repo");
    tui.wait_for("/repo in the editor with the same file", WAIT, |t| {
        composer(t, "/repo").is_some() && png_chip(t)
    });
    enter(&mut tui);
    let choose_repo = |tui: &mut TuiPty, path: &Path| {
        show(tui, "Repository path");
        assert!(!tui.shown("Enter send"));
        let path = path.to_str().unwrap();
        tui.send(path.as_bytes());
        tui.wait_for("full candidate path in source field", WAIT, |t| {
            composer(t, path).is_some()
        });
        enter(tui);
    };
    choose_repo(&mut tui, &nested);
    tui.wait_for("file stays while /repo is consumed locally", WAIT, |t| {
        t.shown("not the root") && png_chip(t) && composer(t, "").is_some()
    });
    tui.send(CAPTION.as_bytes());
    tui.wait_for("literal path caption", WAIT, |t| {
        composer(t, CAPTION).is_some()
    });
    enter(&mut tui);
    tui.wait_for(
        "pre-effect refusal preserves the whole opening",
        WAIT,
        |t| {
            t.shown("Start refused · draft kept")
                && t.shown("exact root")
                && t.shown(CAPTION)
                && png_chip(t)
        },
    );
    let (lead, copy) = reservation(&world, &[&director]);
    assert_eq!(base64(&fs::read(&copy).unwrap()), PNG.trim_end_matches('='));
    if tui.shown("INSERT") {
        tui.key(ESC);
    }
    tui.key(b" cr");
    choose_repo(&mut tui, &repo);
    tui.wait_for(
        "corrected checkout with same image and caption",
        WAIT,
        |t| {
            t.shown("chosen")
                && !t.shown("not the root")
                && !t.shown("Repository path")
                && t.shown(CAPTION)
                && png_chip(t)
        },
    );
    let prompt = attachment_prompt(&format!("Owner message:\n{CAPTION}"), &copy);
    start_report(&mut tui, &world, &director, &lead, &prompt);
    let row = opening(&world, &director, &lead, &prompt, CAPTION);
    assert_eq!(
        row["projectRepository"],
        json!(repo.canonicalize().unwrap())
    );
    assert_eq!(row["lastSettledTurn"]["reportOutcome"], "complete");
    show(&mut tui, "Updates 1");
    tui.key(&[ESC, ESC, b" u"].concat());
    tui.wait_for("verified first report in Updates", WAIT, |t| {
        t.shown("Updates") && t.shown("Turn 1") && t.shown(REPLY) && !t.shown("terminal-imports-v1")
    });
    assert_eq!(world.rows().len(), 2);
    tui.quit();
}

struct QueuedOpening {
    tui: TuiPty,
    director: String,
    lead: String,
    copy: PathBuf,
    slot: PiGateRelease,
}

fn queue_png(world: &mut World, rows: u16, cols: u16, caption: &str) -> QueuedOpening {
    world.config("[limits]\nmax_running = 1\n[notify]\ndesktop = false\nbell = false\n");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let mut tui = open(world, rows, cols, true);
    tui.send(caption.as_bytes());
    paste_png(&mut tui, caption);
    let (lead, copy) = reservation(world, &[&director]);
    let gate = hold(world, "Occupy the slot", "Slot released");
    owner.spawn_named(&world.path("work"), "Occupy the slot", "Slot holder");
    let slot = gate.wait_for_peer();
    enter(&mut tui);
    tui.wait_for("created but still waiting for capacity", WAIT, |t| {
        t.shown("Project created") && t.shown(" · queued")
    });
    let row = owner.row(&lead);
    assert!(tui.shown(&format!("To {}", row["name"].as_str().unwrap())));
    assert_eq!(row["lifecycle"]["state"], "queued");
    assert_eq!(row["parentId"], director);
    assert_eq!(row["projectAuthority"]["handler"], "owner");
    assert!(row["held"].is_null() && row["heldRecovery"].is_null());
    assert!(!tui.shown("Alt+↑ recover"));
    assert!(!world.agent_dir(&lead).join("events.1.log").exists());
    QueuedOpening {
        tui,
        director,
        lead,
        copy,
        slot,
    }
}

#[test]
fn file_only_opening_waits_for_capacity_then_sends_once() {
    let mut world = import_world(Terminal::Clipboard);
    let mut queued = queue_png(&mut world, 24, 120, "");
    let prompt = attachment_prompt("", &queued.copy);
    let gate = world.pi_gate("opening received but not acknowledged");
    let mut exchange = idle_exchange(&prompt, REPLY);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"wait":gate.path()}));
    world.expect_case("worker", vec![exchange]);
    queued.slot.release();
    let received = gate.wait_for_peer();
    // The catalogue is waiting for the same receipt. Don't let that
    // mask the row update retiring the now-written opening's held count.
    queued.tui.collect(std::time::Duration::from_millis(300));
    queued
        .tui
        .wait_for("starting without an unsent opening", WAIT, |t| {
            t.shown("starting") && !t.shown("Held by Demi")
        });
    assert!(world.client().row(&queued.lead)["held"].is_null());
    assert_eq!(prompt_frames(&world, &queued.lead, 1).len(), 1);
    received.release();
    show(&mut queued.tui, REPLY);
    opening(
        &world,
        &queued.director,
        &queued.lead,
        &prompt,
        "Attached files",
    );
    queued.tui.quit();
}

#[test]
fn missing_committed_file_fails_before_prompt_and_recovery_returns_only_text() {
    for (rows, cols, caption) in [(22, 40, None), (22, 40, Some(DRAFT)), (28, 54, Some(DRAFT))] {
        let mut world = import_world(Terminal::Clipboard);
        let text = caption.unwrap_or_default();
        let QueuedOpening {
            mut tui,
            director,
            lead,
            copy,
            slot,
        } = queue_png(&mut world, rows, cols, text);
        // Lose the copy *after* Start committed. Don't simulate a failure by
        // parking a queued project: let the real opening preflight fail.
        fs::remove_file(copy).unwrap();
        slot.release();
        let mut owner = world.client();
        let failed = owner.until(&lead, "failed with unwritten opening", |row| {
            row["lifecycle"]["state"] == "failed" && row["heldRecovery"].is_string()
        });
        assert_eq!(failed["held"], 1);
        let reason = failed["lifecycle"]["message"].as_str().unwrap();
        assert!(reason.contains("Open attachment file"), "{reason}");
        assert!(world.agent_dir(&lead).join("launch.1.json").is_file());
        assert!(prompts(&world, &lead).is_empty());
        show(&mut tui, "Alt+↑ recover text only");
        assert!(tui.shown(" · failed"));
        if composer(&tui, "").is_none() {
            tui.key(b"i");
        }
        tui.wait_for("empty lead Insert", WAIT, |t| composer(t, "").is_some());
        // Legacy held Enter looks like new presses. Neither the burst already
        // in flight nor more presses after the receipt can send a bare caption.
        tui.send(b"\x1b[1;3A\r\r\r\r\r\r\r\r");
        show(&mut tui, "Read-only · not sent");
        tui.key(b"\r\r");
        for expected in [
            "Draft unchanged",
            "Re-attach files",
            "Space a r",
            "Once running",
            "paste or drop",
        ] {
            assert!(tui.shown(expected), "{}", tui.screen());
        }
        if let Some(caption) = caption {
            // The caption may also be the lead name. Require it in the copy.
            assert!(
                tui.screen_rows().windows(2).any(|pair| {
                    pair[0].contains("Recovered text") && pair[1].contains(caption)
                }),
                "{}",
                tui.screen()
            );
        } else {
            assert!(tui.shown("No caption to recover"), "{}", tui.screen());
        }
        tui.key(ESC);
        tui.wait_for("recovery left the draft empty", WAIT, |t| {
            t.shown(" · failed")
                && !t.shown("Held")
                && !t.shown("Alt+d")
                && composer(t, "").is_some()
        });
        let recovered = owner.row(&lead);
        assert!(recovered["heldRecovery"].is_null() && recovered["held"].is_null());
        let receipt = &recovered["lastHeldRecovery"];
        assert_eq!(receipt["expectedHeldRecovery"], failed["heldRecovery"]);

        tui.key(&[ESC, ESC, b" w"].concat());
        show(&mut tui, "Enter open");
        enter(&mut tui);
        show(&mut tui, "Recovered input");
        tui.send(b"j\r");
        show(&mut tui, "Historical read-only copy");
        let history = tui
            .screen()
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            history.contains("Nothing was added to the draft or sent"),
            "{history}"
        );
        assert!(history.contains("Re-attach files") && !history.contains("terminal-imports-v1"));
        assert!(
            history.contains("Space a r") && history.contains("Once running"),
            "{history}"
        );
        tui.quit();

        world.restart();
        let status = world
            .client()
            .ok("project.recoverHeldStatus", receipt.clone());
        assert_eq!(status["cleared"], json!(caption.as_slice()));
        assert!(prompts(&world, &lead).is_empty());
        assert!(prompts(&world, &director).is_empty());
        assert!(!world.agent_dir(&lead).join("events.2.log").exists());
    }
}

fn refused(client: &mut Client, method: &str, params: Value) {
    let error = client.request(method, params).unwrap_err();
    assert_eq!(error["noEffect"], "refused", "{method}: {error}");
}

fn commit_png(client: &mut Client, batch: Value) -> Value {
    client.ok(
        "attachments.write",
        json!({"importId":batch["importId"],"file":0,"data":PNG}),
    );
    let refs = client.ok("attachments.commit", batch);
    assert!(refs[0]["id"].is_string());
    refs[0]["id"].clone()
}

/// Deliberately cross the wire identities the real editor keeps separate.
/// The final create is valid, but Pi reports a different launch model; the
/// receipt cannot be used to issue another opening or recover projected paths.
#[test]
fn project_refs_refuse_chat_and_foreign_drafts_then_hold_on_wrong_launch() {
    const OP: &str = "01M9TH7A28JVDZ30P89K9R0100";
    const OTHER: &str = "01M9TH7A28JVDZ30P89K9R0101";
    let mut world = import_world(Terminal::Clipboard);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let peer = owner.id("director.create", json!({"name":"Studio"}));
    owner.idle(&peer);
    let mut client = Client::connect(&world.runtime().join("demid.sock"));
    let hello = client.ok(
        "hello",
        json!({"client":"tui","protocolVersion":PROTOCOL_VERSION}),
    );
    let generation = hello["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|cap| {
            cap.as_str()?
                .strip_prefix(demi_protocol::attachment::GENERATION_PREFIX)
        })
        .unwrap();
    let draft =
        json!({"id":root,"draftId":"01M9TH7A28JVDZ30P89K9R0102","cacheGeneration":generation});
    let begin = json!({"draft":draft,"files":[{"name":"preview.png"}]});
    let method = "attachments.beginProject";
    let mut agent = world.agent_client(&root);
    for caller in [&mut owner, &mut agent] {
        refused(caller, method, begin.clone());
    }
    let batch = client.ok(method, begin.clone());
    let project = commit_png(&mut client, batch);
    let (lead, _) = reservation(&world, &[&root, &peer]);
    // Use the same director, ULID, name and bytes: only the purpose differs.
    let mut general = begin;
    general["writerLaunch"] = json!(1);
    general["conversationGeneration"] = json!(0);
    let batch = client.ok("attachments.begin", general);
    let chat = commit_png(&mut client, batch);
    refused(
        &mut client,
        "attachments.send",
        json!({"draft":draft,"writerLaunch":1,"conversationGeneration":0,
            "attachments":[project],"text":DRAFT}),
    );
    let create = json!({"directorId":root,"operationId":OP,"text":DRAFT,"model":"other/wire",
        "files":{"draft":draft,"attachments":[project]}});
    let mut wrong_root = create.clone();
    wrong_root["directorId"] = json!(peer);
    let mut relabeled = wrong_root.clone();
    relabeled["files"]["draft"]["id"] = json!(peer);
    let mut stale = create.clone();
    stale["files"]["draft"]["draftId"] = json!(OTHER);
    let mut wrong_ref = create.clone();
    wrong_ref["files"]["attachments"] = json!([chat]);
    for invalid in [wrong_root, relabeled, stale, wrong_ref.clone()] {
        refused(&mut client, "project.create", invalid);
    }
    for caller in [&mut owner, &mut agent] {
        refused(caller, "project.create", create.clone());
    }
    assert_eq!(world.rows().len(), 2);

    let receipt = client.ok("project.create", create.clone());
    assert_eq!(receipt["leadId"], lead);
    let failed = owner.until(&lead, "wrong launch model, unwritten opening", |r| {
        r["lifecycle"]["state"] == "failed" && r["heldRecovery"].is_string()
    });
    assert!(
        failed["lifecycle"]["message"]
            .as_str()
            .unwrap()
            .contains("other/wire")
    );
    let recovered = client.ok(
        "project.recoverHeld",
        json!({"id":lead,
        "authority":{"leadId":lead,"revision":1},"expectedHeldRecovery":failed["heldRecovery"]}),
    );
    assert_eq!(recovered["cleared"], json!([DRAFT]));
    assert!(
        recovered["heldQueueWarning"]
            .as_str()
            .unwrap()
            .contains("Re-attach")
    );
    assert_eq!(client.ok("project.create", create.clone()), receipt);
    refused(&mut client, "project.create", wrong_ref);
    let mut consumed = create;
    consumed["operationId"] = json!(OTHER);
    refused(&mut client, "project.create", consumed);
    assert_eq!(world.rows().len(), 3);
    for id in [root, peer, lead] {
        assert!(prompts(&world, &id).is_empty());
        assert!(!world.agent_dir(&id).join("events.2.log").exists());
    }
}

mod gesture;
