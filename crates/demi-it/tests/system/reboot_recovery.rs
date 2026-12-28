//! A previous boot is simulated only in disposable, already stopped fake-Pi
//! fixtures. The real guard supplies the lock, launch, and process witnesses.
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use demi_protocol::daemon::{ResumeResult, WriterReview};
use serde_json::{Value, json};

use crate::common::{
    BIN, Client, WAIT, World, ensure_director, pi_pid, pi_text_exchange, wait, wait_for_child_exit,
};
use crate::pty::{ESC, TuiPty};

const PROMPT: &str = "original recovery fixture prompt";
const REPLY: &str = "persisted before the interruption";
const GROUP: &str = "writer.headless-1.group.json";
const PROOF: &str = "writer.headless-1.proof";
const CONFIRM: &str = "--confirm-writer-stopped";

fn sandbox() -> World {
    let mut world = World::sandbox();
    // Use a direct exec, never an intermediate process that might detach.
    let pi = world.path("pi");
    fs::write(&pi, "#!/bin/sh\nexec \"$DEMI_IT_BIN\" scripted-pi \"$@\"\n").unwrap();
    fs::set_permissions(&pi, fs::Permissions::from_mode(0o700)).unwrap();
    world.extra_env.extend([
        (
            "PATH".into(),
            format!(
                "{}:{}",
                world.path("").display(),
                std::env::var("PATH").unwrap()
            ),
        ),
        ("DEMI_PI_COMMAND".into(), r#"["pi"]"#.into()),
        ("DEMI_IT_BIN".into(), BIN.into()),
    ]);
    world.start_daemon(&[]);
    world
}

fn worker(world: &World, name: &str) -> String {
    world.ok(&["agent", "dispatch", "--name", name, PROMPT]);
    world.idle(name)["id"].as_str().unwrap().into()
}

struct PriorWriter {
    id: String,
    dir: PathBuf,
    group: Value,
}

fn interrupt<const N: usize>(world: &mut World, ids: [String; N]) -> [PriorWriter; N] {
    let pids = ids.each_ref().map(|id| pi_pid(world, id, 1));
    world.kill_daemon();
    std::array::from_fn(|i| {
        let id = &ids[i];
        let dir = world.agent_dir(id);
        let proof = dir.join(PROOF);
        wait_for_child_exit(pids[i]);
        assert!(wait(|| proof.exists()));
        assert_eq!(fs::read_to_string(&proof).unwrap(), "headless-1 reaped\n");
        // Reconstruct an unresolved fence *after* the fixture guard has
        // reaped the child and written its proof. Never stage this live.
        fs::remove_file(proof).unwrap();
        let group = serde_json::from_slice(&fs::read(dir.join(GROUP)).unwrap()).unwrap();
        PriorWriter {
            id: id.clone(),
            dir,
            group,
        }
    })
}

fn native_domain(group: &Value) -> &str {
    let domain = group["domain"]
        .as_object()
        .expect("fixture needs a native boot witness");
    assert_eq!(domain.len(), 1, "expected one native process domain");
    domain.keys().next().unwrap()
}

fn previous_boot(group: &Value, legacy: bool) -> Value {
    let mut previous = group.clone();
    let platform = native_domain(group);
    // Distinct, nonzero, syntactically valid boot UUID. Keep the real lock
    // identity and machine digest; the test never changes the running host.
    let old = "f7b47744-a39b-446d-a21c-4911d27d4689";
    let boot = group["domain"][platform]["boot"].as_str().unwrap();
    previous["domain"][platform]["boot"] = json!(if boot.eq_ignore_ascii_case(old) {
        "a0d3c35e-55ed-407c-acd8-59eaf4015721"
    } else {
        old
    });
    if legacy {
        previous.as_object_mut().unwrap().remove("machine");
    }
    previous
}

fn write_group(dir: &Path, group: &Value) {
    fs::write(dir.join(GROUP), serde_json::to_vec(group).unwrap()).unwrap();
}

impl PriorWriter {
    fn assert_fenced(&self, owner: &mut Client) {
        assert_eq!(owner.row(&self.id)["lifecycle"]["state"], "interrupted");
        assert!(
            !self.dir.join(PROOF).exists(),
            "writer proof appeared without recovery"
        );
        assert!(
            !self.dir.join("exit.1.json").exists(),
            "recovery fabricated an exit receipt"
        );
        assert!(
            !self.dir.join("launch.2.json").exists(),
            "replacement writer launched"
        );
        assert_eq!(
            fs::read_to_string(self.dir.join("writer.may-start")).unwrap(),
            "headless-1\n"
        );
    }

    fn assert_recovered(&self, world: &World, proof: &str) {
        let mut owner = world.client();
        owner.idle(&self.id);
        pi_pid(world, &self.id, 2);
        let session = |launch| {
            let manifest: Value = serde_json::from_slice(
                &fs::read(self.dir.join(format!("launch.{launch}.json"))).unwrap(),
            )
            .unwrap();
            let argv = manifest["argv"].as_array().unwrap();
            let session = argv.iter().position(|arg| arg == "--session").unwrap();
            argv[session + 1].clone()
        };
        assert_eq!(
            session(1),
            session(2),
            "Resume must reopen the exact Pi session"
        );
        assert_eq!(
            fs::read_to_string(self.dir.join(PROOF)).unwrap(),
            format!("headless-1 {proof}\n")
        );
        assert_eq!(
            fs::read_to_string(self.dir.join("writer.may-start")).unwrap(),
            "headless-2\n"
        );
        assert!(
            !self.dir.join("exit.1.json").exists(),
            "recovery fabricated an exit receipt"
        );
        let transcript = owner.transcript(&self.id);
        let user_texts: Vec<_> = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["update"])
            .filter(|update| update["sessionUpdate"] == "user_message_chunk")
            .filter_map(|update| update["content"]["text"].as_str())
            .collect();
        assert_eq!(
            user_texts,
            [PROMPT],
            "the prior prompt was lost or replayed"
        );
        assert!(
            transcript.to_string().contains(REPLY),
            "persisted Pi history was lost"
        );
    }
}

fn resume_params(id: &str, confirm: Option<&WriterReview>) -> Value {
    let mut params = json!({"id":id,"repair":true,"reviewWriter":true});
    if let Some(confirm) = confirm {
        params["confirmWriterStopped"] = json!(confirm);
    }
    params
}

fn review(owner: &mut Client, prior: &PriorWriter) -> WriterReview {
    let response: ResumeResult =
        serde_json::from_value(owner.ok("agents.resume", resume_params(&prior.id, None))).unwrap();
    assert!(!response.recovered_after_reboot);
    let review = response
        .writer_review
        .expect("legacy changed boot needs an exact review");
    assert_eq!(review.launch, 1);
    assert!(!review.token.is_empty());
    prior.assert_fenced(owner);
    review
}

fn failure(output: Output) -> String {
    assert!(
        !output.status.success(),
        "command unexpectedly succeeded: {output:?}"
    );
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn cli_targeted_resume_recovers_a_verified_prior_boot_only_on_explicit_resume() {
    let mut world = sandbox();
    world.expect_prompt(PROMPT, REPLY);
    let id = worker(&world, "w1");
    let [prior] = interrupt(&mut world, [id]);
    let verified = if let Some(machine) = prior.group.get("machine") {
        assert_eq!(machine.as_str().map(str::len), Some(64));
        true
    } else {
        false
    };
    write_group(&prior.dir, &previous_boot(&prior.group, false));
    world.start_daemon(&[]);
    let mut owner = world.client();
    prior.assert_fenced(&mut owner);
    failure(world.demi(&["agent", "resume", "--all"]));
    for params in [
        json!({"id":prior.id}),
        json!({"id":prior.id,"requireEligible":true}),
    ] {
        assert!(owner.request("agents.resume", params).is_err());
    }
    assert!(
        owner
            .request(
                "agents.send",
                json!({"id":prior.id,"text":"not a recovery action"})
            )
            .is_err()
    );
    assert!(
        world
            .agent_client(&prior.id)
            .request("agents.resume", json!({"id":prior.id,"repair":true}))
            .is_err()
    );
    prior.assert_fenced(&mut owner);
    if verified {
        let output = world.ok(&["agent", "resume", "w1"]);
        assert_eq!(
            output,
            "w1: resumed after reboot (previous writer verified stopped)\n"
        );
        prior.assert_recovered(&world, "rebooted");
    } else {
        let denied = failure(world.demi(&["agent", "resume", "w1"]));
        assert!(denied.contains(CONFIRM), "{denied}");
        prior.assert_fenced(&mut owner);
        world.ok(&["agent", "resume", "w1", CONFIRM]);
        prior.assert_recovered(&world, "owner-verified-stopped");
    }
}

#[test]
fn cli_confirmation_requires_one_named_target_and_does_not_report_review_as_resume() {
    let mut world = sandbox();
    world.expect_prompt(PROMPT, REPLY);
    let ids = [worker(&world, "w1"), worker(&world, "w2")];
    let [first, second] = interrupt(&mut world, ids);
    for prior in [&first, &second] {
        write_group(&prior.dir, &previous_boot(&prior.group, true));
    }
    world.start_daemon(&[]);
    let reason = failure(world.demi(&["agent", "resume", "w1"]));
    assert!(
        reason.contains(CONFIRM) && reason.contains("w1"),
        "missing targeted next step: {reason}"
    );
    failure(world.demi(&["agent", "resume", "--all", CONFIRM]));
    failure(world.demi(&["agent", "resume", "w1", "w2", CONFIRM]));
    failure(world.demi(&["agent", "resume", CONFIRM]));
    let mut owner = world.client();
    first.assert_fenced(&mut owner);
    second.assert_fenced(&mut owner);
    let outcome = world.ok(&["agent", "resume", "w1", CONFIRM]);
    assert!(
        outcome.contains("w1") && outcome.contains("resumed"),
        "{outcome}"
    );
    first.assert_recovered(&world, "owner-verified-stopped");
    second.assert_fenced(&mut owner);
}

#[test]
fn review_is_read_only_and_confirmation_is_exact_owner_only_and_single_use() {
    let mut world = sandbox();
    world.expect_prompt(PROMPT, REPLY);
    let ids = [worker(&world, "w1"), worker(&world, "w2")];
    let [first, second] = interrupt(&mut world, ids);
    for prior in [&first, &second] {
        write_group(&prior.dir, &previous_boot(&prior.group, true));
    }
    world.start_daemon(&[]);
    let mut owner = world.client();
    assert!(
        owner
            .request("agents.resume", json!({"id":first.id,"repair":true}))
            .is_err(),
        "legacy client mistook review for a launch"
    );
    assert!(
        owner
            .request(
                "agents.resume",
                json!({"id":first.id,"repair":true,"requireEligible":true,"reviewWriter":true})
            )
            .is_err()
    );
    let exact = review(&mut owner, &first);
    let other = review(&mut owner, &second);
    assert_ne!(
        exact, other,
        "review must bind the exact target, not just launch number"
    );
    let mut bridge = world.agent_client(&first.id);
    assert!(
        bridge
            .request("agents.resume", resume_params(&first.id, None))
            .is_err()
    );
    assert!(
        bridge
            .request("agents.resume", resume_params(&first.id, Some(&exact)))
            .is_err()
    );
    let stale_launch = WriterReview {
        launch: 2,
        ..exact.clone()
    };
    let stale_token = WriterReview {
        token: format!("{}-changed", exact.token),
        ..exact.clone()
    };
    for stale in [&other, &stale_launch, &stale_token] {
        let error = owner
            .request("agents.resume", resume_params(&first.id, Some(stale)))
            .expect_err("stale writer review was accepted");
        assert_eq!(error["noEffect"], "refused", "{error}");
    }
    // A reviewable witness can still change before the owner commits.
    let mut changed = previous_boot(&first.group, true);
    let pid = changed["pid"].as_i64().unwrap();
    changed["pid"] = json!(pid + 1);
    changed["pgid"] = json!(pid + 1);
    write_group(&first.dir, &changed);
    let error = owner
        .request("agents.resume", resume_params(&first.id, Some(&exact)))
        .expect_err("old review was accepted after the writer witness changed");
    assert_eq!(error["noEffect"], "refused", "{error}");
    let exact = review(&mut owner, &first);
    // Recheck the exclusive lock at commitment, not only when showing review.
    let lock = File::open(first.dir.join("shim.lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(
        owner
            .request("agents.resume", resume_params(&first.id, Some(&exact)))
            .is_err()
    );
    first.assert_fenced(&mut owner);
    second.assert_fenced(&mut owner);
    drop(lock);
    let receipt: ResumeResult =
        serde_json::from_value(owner.ok("agents.resume", resume_params(&first.id, Some(&exact))))
            .unwrap();
    assert!(receipt.writer_review.is_none() && receipt.recovered_after_reboot);
    first.assert_recovered(&world, "owner-verified-stopped");
    assert!(
        owner
            .request("agents.resume", resume_params(&first.id, Some(&exact)))
            .is_err()
    );
    assert!(!first.dir.join("launch.3.json").exists());
    second.assert_fenced(&mut owner);
}

#[test]
fn neither_review_nor_cli_confirmation_can_bypass_unverifiable_witnesses() {
    let mut world = sandbox();
    world.expect_prompt(PROMPT, REPLY);
    let id = worker(&world, "w1");
    let [prior] = interrupt(&mut world, [id]);
    let good = previous_boot(&prior.group, true);
    let platform = native_domain(&prior.group);
    let mut nil_boot = good.clone();
    nil_boot["domain"][platform]["boot"] = json!("00000000-0000-0000-0000-000000000000");
    let mut foreign = good.clone();
    let zero_digest = "0".repeat(64);
    foreign["machine"] = json!(if prior.group["machine"] == zero_digest {
        "f".repeat(64)
    } else {
        zero_digest
    });
    let mut wrong_generation = good.clone();
    wrong_generation["generation"] = json!("headless-2");
    let mut ambiguous = good.clone();
    ambiguous["domain"] = Value::Null;
    let mut cases = vec![
        ("nil boot ID", nil_boot),
        ("different machine", foreign),
        ("wrong generation", wrong_generation),
        ("missing process domain", ambiguous),
    ];
    if platform == "Linux" {
        let mut same_boot_other_namespace = prior.group.clone();
        let inode = same_boot_other_namespace["domain"][platform]["ino"]
            .as_u64()
            .unwrap();
        same_boot_other_namespace["domain"][platform]["ino"] = json!(inode ^ 1);
        cases.push((
            "other namespace on the current boot",
            same_boot_other_namespace,
        ));
    }
    world.start_daemon(&[]);
    let mut owner = world.client();
    for (description, invalid) in cases {
        write_group(&prior.dir, &invalid);
        assert!(
            owner
                .request("agents.resume", resume_params(&prior.id, None))
                .is_err(),
            "offered review for {description}"
        );
        failure(world.demi(&["agent", "resume", "w1", CONFIRM]));
        prior.assert_fenced(&mut owner);
    }
    write_group(&prior.dir, &good);
    review(&mut owner, &prior);
}

#[test]
fn tui_general_reboot_review_cancels_and_requires_separate_confirmation() {
    for (cols, rows) in [(120, 24), (54, 28), (40, 22)] {
        let mut world = sandbox();
        world.expect_case("director", vec![pi_text_exchange(PROMPT, REPLY)]);
        let mut owner = world.client();
        let id = ensure_director(&mut owner);
        owner.ok("agents.send", json!({"id":id,"text":PROMPT}));
        assert!(wait(|| owner.transcript(&id).to_string().contains(REPLY)));
        owner.idle(&id);
        let [prior] = interrupt(&mut world, [id]);
        write_group(&prior.dir, &previous_boot(&prior.group, true));
        world.start_daemon(&[]);
        let mut owner = world.client();
        let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
        tui.wait_for("interrupted General with its restored history", WAIT, |t| {
            general_has_status(t, " · interrupted") && t.shown(REPLY)
        });
        tui.send(b" ar");
        wait_for_reboot_review(&mut tui, &prior.id);
        prior.assert_fenced(&mut owner);
        tui.send(ESC);
        tui.wait_for(
            "returned to interrupted General without recovery",
            WAIT,
            |t| general_has_status(t, " · interrupted") && !t.shown(REVIEW_TITLE),
        );
        prior.assert_fenced(&mut owner);
        tui.send(b" ar");
        wait_for_reboot_review(&mut tui, &prior.id);
        prior.assert_fenced(&mut owner);
        tui.key(b"\r\x1b[121;1:2u"); // Enter and a repeated y are not consent.
        assert!(tui.shown(REVIEW_TITLE));
        prior.assert_fenced(&mut owner);
        tui.send(b"y");
        tui.wait_for("same General idle after recovery", WAIT, |t| {
            general_has_status(t, " · idle") && !t.shown(REVIEW_TITLE) && t.shown(REPLY)
        });
        prior.assert_recovered(&world, "owner-verified-stopped");
        tui.quit();
    }
}

const REVIEW_TITLE: &str = "Confirm old writer stopped";

fn general_has_status(tui: &TuiPty, status: &str) -> bool {
    tui.shown("To director")
        && tui
            .current_chat_telemetry()
            .is_some_and(|line| line.contains(status))
}

fn wait_for_reboot_review(tui: &mut TuiPty, id: &str) {
    tui.wait_for("painted prior writer review for director", WAIT, |t| {
        t.shown(REVIEW_TITLE)
            && t.shown("director")
            && t.shown(id)
            && t.shown("Prior writer launch: 1")
            && t.shown("y Confirm & resume")
            && t.shown("Esc Cancel")
    });
}
