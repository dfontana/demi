//! demid end to end (M1 ticket 06): the real daemon and scripted Pi RPC as
//! separate processes under a temporary HOME and runtime dir. No network,
//! no credentials, nothing of the owner's.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use crate::common;
use common::{
    BIN, Client, WAIT, World, ensure_director, pi_pid, sql, wait, wait_for, wait_for_child_exit,
};
use demi_protocol::{PROTOCOL_VERSION, daemon::RpcError};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};

mod queue_journeys;

#[test]
fn limits_queue_fifo_survives_restart_and_drains_on_park() {
    let mut w = World::new();
    w.limits(2, 3);
    w.start();
    let mut c = w.client();
    // Only workers mid-turn hold slots.
    let task_a = busy(&w, "capacity blocker A");
    let a = c.spawn(&w.path("work"), &task_a);
    let task_b = busy(&w, "capacity blocker B");
    let b = c.spawn(&w.path("work"), &task_b);
    c.working(&a);
    c.working(&b);
    let task_third = held_case(&w, "worker", "capacity blocker C", &[]);
    let third = c.spawn(&w.path("work"), &task_third);
    let fourth_task = text_case(&w, "fourth", "fourth done");
    text_case(&w, "jump queue", "queue jumped");
    let fourth = c.spawn(&w.path("work"), &fourth_task);
    for id in [&third, &fourth] {
        assert_eq!(c.row(id)["lifecycle"]["state"], "queued");
        assert!(
            !w.agent_dir(id).exists(),
            "no agent directory, manifest or launch before admission"
        );
    }
    // A send to a queued agent is held for its admission, not refused.
    assert_eq!(
        c.ok("agents.send", json!({"id":fourth,"text":"jump queue"})),
        "queued"
    );
    assert!(c.request("agents.resume", json!({"id":third})).is_err());
    assert!(c.request("attach.begin", json!({"id":third})).is_err());
    let mut cli = Command::new(BIN);
    w.env(&mut cli);
    let out = cli.arg("agent").arg("ls").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("queued"));

    w.limits(1, 3);
    w.restart();
    let mut c = w.client();
    assert_eq!(c.row(&a)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.row(&b)["lifecycle"]["state"], "interrupted");
    c.working(&third);
    assert_eq!(
        c.row(&fourth)["lifecycle"]["state"],
        "queued",
        "strict FIFO"
    );
    c.ok("agents.stop", json!({"id":third,"mode":"park"}));
    c.idle(&fourth);
    assert!(wait(|| c.user_texts(&fourth) == ["fourth", "jump queue"]));
}

#[test]
fn limits_no_queue_refuses_without_a_row_and_queued_stop_cancels_intent() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let task_a = busy(&w, "no-queue blocker");
    let a = c.spawn(&w.path("work"), &task_a);
    c.working(&a);
    let err = c
        .request(
            "agents.spawn",
            json!({"role":"worker","cwd":w.path("work"),"noQueue":true}),
        )
        .unwrap_err();
    assert!(err["message"].as_str().unwrap().contains("no_queue"));
    let mut cli = Command::new(BIN);
    w.env(&mut cli);
    let out = cli
        .args(["agent", "dispatch", "--no-queue", "not admitted"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("capacity limit"));
    assert_eq!(c.ok("agents.list", json!({})).as_array().unwrap().len(), 1);
    let stopped = c.spawn(&w.path("work"), "never run");
    let killed = c.spawn(&w.path("work"), "never run either");
    c.ok("agents.stop", json!({"id":killed,"mode":"kill"}));
    assert_eq!(c.row(&killed)["lifecycle"]["state"], "stopped");
    assert!(!w.agent_dir(&killed).exists());
    let next_task = text_case(&w, "next", "next admitted");
    let next = c.spawn(&w.path("work"), &next_task);
    c.ok("agents.stop", json!({"id":stopped,"mode":"park"}));
    assert_eq!(c.row(&stopped)["lifecycle"]["state"], "parked");
    w.restart();
    let mut c = w.client();
    assert_eq!(c.row(&a)["lifecycle"]["state"], "interrupted");
    c.idle(&next);
    assert!(!w.agent_dir(&stopped).exists());
    assert_eq!(c.row(&stopped)["lifecycle"]["state"], "parked");
    c.ok("agents.remove", json!({"id":stopped}));
}

#[test]
fn guarded_unpark_cannot_consume_a_parked_first_dispatchs_original_task() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let blocker = busy(&w, "occupy the only slot");
    let blocker = c.spawn(&w.path("work"), &blocker);
    c.working(&blocker);
    let task = text_case(&w, "original task", "the original task ran");
    let target = c.spawn(&w.path("work"), &task);
    assert_eq!(c.row(&target)["lifecycle"]["state"], "queued");
    c.ok("agents.stop", json!({"id":target,"mode":"park"}));
    let error = c
        .request("agents.unpark", json!({"id":target}))
        .unwrap_err();
    assert_eq!(error["code"], demi_protocol::daemon::RpcError::NOT_ELIGIBLE);
    assert!(error["message"].as_str().unwrap().contains("original task"));
    assert_eq!(c.row(&target)["lifecycle"]["state"], "parked");
    assert!(!w.agent_dir(&target).join("launch.1.json").exists());

    c.ok("agents.stop", json!({"id":blocker,"mode":"kill"}));
    let error = c
        .request("agents.unpark", json!({"id":blocker}))
        .unwrap_err();
    assert_eq!(error["code"], demi_protocol::daemon::RpcError::NOT_ELIGIBLE);
    assert!(!w.agent_dir(&blocker).join("launch.2.json").exists());
    // An explicit Resume still finds the original task in spec.task.
    c.ok("agents.resume", json!({"id":target}));
    c.idle_after_reply(&target, "the original task ran");
    assert_eq!(c.user_texts(&target), [task]);
    assert!(!w.agent_dir(&target).join("launch.2.json").exists());
}

#[test]
fn limits_send_relaunch_queues_its_prompt_durably_and_exit_releases_capacity() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let first_task = text_case(&w, "first", "first done");
    text_case(&w, "saved prompt", "saved prompt handled");
    let a = c.spawn(&w.path("work"), &first_task);
    c.idle(&a);
    c.ok("agents.stop", json!({"id":a,"mode":"park"}));
    let blocker_task = busy(&w, "durable send blocker");
    let b = c.spawn(&w.path("work"), &blocker_task);
    c.working(&b);
    assert_eq!(
        c.ok("agents.send", json!({"id":a,"text":"saved prompt"})),
        "queued"
    );
    assert_eq!(c.row(&a)["lifecycle"]["state"], "queued");
    assert!(!w.agent_dir(&a).join("launch.2.json").exists());
    w.restart();
    let mut c = w.client();
    c.until(&b, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    c.idle(&a);
    assert!(
        c.messages(&a)
            .iter()
            .any(|(_, text)| text == "saved prompt handled")
    );
    assert_eq!(
        c.row(&b)["lifecycle"]["state"],
        "interrupted",
        "never auto-resume a crash"
    );
}

#[test]
fn limits_restart_admits_queued_intent_but_not_an_interrupted_turn() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let crash_task = busy(&w, "crash this active turn");
    let crashed = c.spawn(&w.path("work"), &crash_task);
    c.working(&crashed);
    let queued_task = text_case(&w, "pending explicit dispatch", "queued task done");
    let queued = c.spawn(&w.path("work"), &queued_task);
    let pid = pi_pid(&w, &crashed, 1);
    w.kill_daemon();
    wait_for_child_exit(pid);
    w.start();
    let mut c = w.client();
    c.idle(&queued);
    assert_eq!(c.row(&crashed)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&crashed).join("launch.2.json").exists());
}

#[test]
fn limits_a_failed_admission_releases_its_slot_for_the_next_intent() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let blocker_task = held_case(&w, "worker", "failed workspace blocker", &[]);
    let a = c.spawn(&w.path("work"), &blocker_task);
    c.working(&a);
    let repo = w.init_repo("late-failure", "seed", "base\n", true);
    let bad = c.id(
        "agents.spawn",
        json!({"role":"worker","cwd":repo, "workspace":{"kind":"isolated", "base":"main"}}),
    );
    let next_task = text_case(&w, "after failed workspace", "after failure admitted");
    let next = c.spawn(&w.path("work"), &next_task);
    assert!(!w.agent_dir(&bad).exists());
    let path = PathBuf::from(c.row(&bad)["cwd"].as_str().unwrap());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "unowned obstruction").unwrap();
    c.ok("agents.stop", json!({"id":a,"mode":"park"}));
    c.until(&bad, "failed workspace", |r| {
        r["lifecycle"]["state"] == "failed"
    });
    c.idle(&next);
}

#[test]
fn limits_writers_use_canonical_repo_and_shared_readers_do_not_count() {
    let mut w = World::new();
    w.limits(8, 1);
    let repo = w.repo("repo");
    let other_repo = w.repo("other-repo");
    let external = w.path("work/external");
    w.jj(
        &repo,
        &[
            "workspace",
            "add",
            "-r",
            "@-",
            "--name",
            "external",
            external.to_str().unwrap(),
        ],
    );
    let alias = w.path("work/alias");
    std::os::unix::fs::symlink(&external, &alias).unwrap();
    w.start();
    let mut c = w.client();
    let spawn_writer = |c: &mut Client, cwd: &Path, task: &str| {
        c.id("agents.spawn", json!({"role":"worker","cwd":cwd,"task":task, "workspace":{"kind":"isolated","base":"@-"}}))
    };
    let task_a = held_case(&w, "worker", "canonical repo writer", &[]);
    let a = spawn_writer(&mut c, &repo, &task_a);
    let first = c.working(&a);
    let reader_task = busy(&w, "shared reader does not count");
    let reader = c.spawn(&repo, &reader_task);
    c.working(&reader);
    let other_task = busy(&w, "other repo writer");
    let other_writer = spawn_writer(&mut c, &other_repo, &other_task);
    c.working(&other_writer); // a different repo has its own writer allowance
    let alias_task = held_case(&w, "worker", "canonical alias writer", &[]);
    let b = spawn_writer(&mut c, &alias, &alias_task);
    text_case(&w, "joined", "joined workspace task done");
    let join = c.id("agents.spawn", json!({"role":"worker","cwd":repo,"task":"joined", "workspace":{"kind":"join","workspace_id":first["workspaceId"]}}));
    for id in [&b, &join] {
        let row = c.row(id);
        assert_eq!(row["lifecycle"]["state"], "queued");
        assert!(row["workspaceId"].is_string());
        assert!(!w.agent_dir(id).exists());
    }
    assert_eq!(c.row(&join)["workspaceId"], first["workspaceId"]);
    assert!(!Path::new(c.row(&b)["cwd"].as_str().unwrap()).exists());
    c.ok("agents.stop", json!({"id":a,"mode":"park"}));
    c.working(&b);
    assert_eq!(c.row(&join)["lifecycle"]["state"], "queued");
    let refused = c
        .request("workspaces.forget", json!({"id":a,"deleteDir":true}))
        .unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("still used by agent"),
        "queued join protects its workspace: {refused}"
    );
    c.ok("agents.stop", json!({"id":b,"mode":"park"}));
    c.idle(&join);
    assert_eq!(c.row(&join)["workspaceId"], first["workspaceId"]);
}

#[test]
fn limits_concurrent_dispatch_and_resume_share_one_admission_gate() {
    let mut w = World::new();
    w.limits(2, 3);
    w.start();
    let mut c = w.client();
    text_case(&w, "park then resume", "resumed after park");
    let parked = c.spawn(&w.path("work"), "park then resume");
    c.idle(&parked);
    c.ok("agents.stop", json!({"id":parked,"mode":"park"}));
    let sock = w.runtime().join("demid.sock");
    let cwd = w.path("work");
    let capacity_task = busy(&w, "concurrent capacity blocker");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(9));
    std::thread::scope(|scope| {
        for n in 0..9 {
            let (sock, cwd, barrier, parked, capacity_task) = (
                sock.clone(),
                cwd.clone(),
                barrier.clone(),
                parked.clone(),
                capacity_task.clone(),
            );
            scope.spawn(move || {
                let mut c = Client::connect(&sock);
                c.ok(
                    "hello",
                    json!({"client":"cli","protocolVersion":PROTOCOL_VERSION}),
                );
                barrier.wait();
                if n == 0 {
                    c.ok("agents.resume", json!({"id":parked}));
                } else {
                    c.spawn(&cwd, &capacity_task);
                }
            });
        }
    });
    // Only a launch or a turn holds a slot (§11). The spawns stay mid-turn;
    // the resumed agent has no prompt, so once idle it frees its slot for one
    // more spawn. Never more than two hold slots, and the gate refills to two.
    let state = |r: &Value| {
        r["lifecycle"]["state"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let mut last = Value::Null;
    let settled = wait(|| {
        last = c.ok("agents.list", json!({}));
        let rows = last.as_array().unwrap();
        let holders = rows
            .iter()
            .filter(|r| {
                state(r) == "starting"
                    || state(r) == "running"
                        && !matches!(
                            r["status"].as_str(),
                            Some("idle" | "error" | "rate_limited")
                        )
            })
            .count();
        assert!(holders <= 2, "over-admitted: {last}");
        let queued = rows.iter().filter(|r| state(r) == "queued").count();
        let resumed_idle = rows
            .iter()
            .any(|r| r["id"] == parked.as_str() && state(r) == "running" && r["status"] == "idle");
        holders == 2 && queued == if resumed_idle { 6 } else { 7 }
    });
    assert!(settled, "{last}");
    // Starting already counts as a holder. Let both fake peers finish their
    // prompt output before World teardown closes the daemon pipes.
    assert!(wait(|| {
        c.ok("agents.list", json!({}))
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| {
                let id = row["id"].as_str().unwrap();
                fs::read_to_string(w.agent_dir(id).join("events.1.log")).is_ok_and(|log| {
                    log.lines().any(|line| {
                        line.contains("\"type\":\"message_end\"") && line.contains(&capacity_task)
                    })
                })
            })
            .count()
            == 2
    }));
}

#[test]
fn limits_directors_are_exempt_from_capacity_and_never_park() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let worker_task = busy(&w, "director-exempt blocker");
    let worker = c.spawn(&w.path("work"), &worker_task);
    c.working(&worker);
    // Capacity is full, yet the director is admitted and takes no slot.
    let d = c.id("director.ensure", json!({}));
    c.idle(&d);
    let queued_task = text_case(&w, "queued behind the worker", "queue admitted");
    let queued = c.spawn(&w.path("work"), &queued_task);
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    let err = c
        .request("agents.stop", json!({"id":d,"mode":"park"}))
        .unwrap_err();
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("directors never park")
    );
    // Stopping the director frees no worker slot.
    c.ok("agents.stop", json!({"id":d,"mode":"kill"}));
    c.until(&d, "stopped", |r| r["lifecycle"]["state"] == "stopped");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    c.ok("agents.stop", json!({"id":worker,"mode":"kill"}));
    c.idle(&queued);
}

#[test]
fn rate_limited_director_relaunches_on_owner_send_at_full_capacity() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let d = c.id("director.ensure", json!({}));
    c.idle(&d);
    let worker_task = busy(&w, "rate-limited director blocker");
    let worker = c.spawn(&w.path("work"), &worker_task);
    c.working(&worker);
    let queued_task = text_case(&w, "queued behind the worker", "queue admitted");
    let queued = c.spawn(&w.path("work"), &queued_task);
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    error_case(
        &w,
        "director",
        "trigger rate limit",
        "429 rate limit exceeded",
    );
    c.ok("agents.send", json!({"id":d,"text":"trigger rate limit"}));
    c.until(&d, "rate limited", |r| {
        r["lifecycle"]["state"] == "stopped" && r["lifecycle"]["reason"] == "rate_limited"
    });
    // The stopped row precedes guard shutdown; a dead child can still be
    // awaiting daemon classification. Wait for this launch's exit receipt.
    assert!(wait(|| w.agent_dir(&d).join("exit.1.json").exists()));
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");

    let resume = common::pi_resume_text(&w, &d, 1, "the previous turn stopped on a rate limit");
    let continuation = format!("{resume}\n\nowner: carry on");
    text_case_role(&w, "director", &continuation, "director continued");
    assert_eq!(
        c.ok("agents.send", json!({"id":d,"text":"owner: carry on"})),
        "relaunched"
    );
    c.idle(&d);
    assert!(
        c.messages(&d)
            .contains(&("agent_message_chunk".into(), "director continued".into()))
    );
    assert_eq!(
        c.row(&queued)["lifecycle"]["state"],
        "queued",
        "director does not consume worker capacity"
    );
    c.ok("agents.stop", json!({"id":worker,"mode":"kill"}));
    c.idle(&queued);
}

#[path = "../capacity/mod.rs"]
mod capacity_cases;
#[path = "../delivery/mod.rs"]
mod delivery_cases;
#[path = "../desktop/mod.rs"]
mod desktop_cases;
#[path = "../integration/director_threads.rs"]
mod director_threads_cases;
#[path = "../integration/mod.rs"]
mod integration_cases;
#[path = "../mcp/mod.rs"]
mod mcp_cases;
#[path = "../push/mod.rs"]
pub(crate) mod push_cases;

impl World {
    fn new() -> Self {
        let world = Self::socket_only();
        fs::write(
            world.path("jj.toml"),
            "[snapshot]\nauto-update-stale = false\n",
        )
        .unwrap();
        world
    }

    fn limits(&self, running: u32, writers: u32) {
        self.config(format!(
            "[limits]\nmax_running = {running}\nwriters_per_repo = {writers}\n"
        ));
    }

    fn repo(&self, name: &str) -> PathBuf {
        self.init_repo(name, "seed", "base\n", false)
    }

    fn start(&mut self) {
        self.start_daemon(&[]);
    }

    fn start_with_pi(&mut self, command: Value) {
        self.start_daemon(&[("DEMI_PI_COMMAND", &command.to_string())]);
    }
}

/// Register one exact prompt/response exchange; no prompt is inferred or echoed.
fn text_case_role_mode(w: &World, role: &str, input: &str, output: &str, behavior: &str) -> String {
    let mut exchange = common::pi_text_exchange(input, output);
    exchange["expect"]["streamingBehavior"] = json!(behavior);
    w.expect_case(role, vec![exchange]);
    input.to_owned()
}

fn text_case_role(w: &World, role: &str, input: &str, output: &str) -> String {
    text_case_role_mode(w, role, input, output, "steer")
}

fn text_case(w: &World, input: &str, output: &str) -> String {
    text_case_role(w, "worker", input, output)
}

fn prompt_record(text: &str) -> Value {
    json!({"type":"message_end","message":{"role":"user","content":[{"type":"text","text":text}]}})
}

fn held_case(w: &World, role: &str, input: &str, queued: &[(&str, bool)]) -> String {
    let (mut steering, mut follow_up): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut steps = vec![json!({
        "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(input)}
        ]
    })];
    for (text, follow) in queued {
        if *follow {
            follow_up.push((*text).to_owned());
        } else {
            steering.push((*text).to_owned());
        }
        steps.push(json!({
            "expect":{"type":"prompt","message":text,"streamingBehavior":if *follow {"followUp"} else {"steer"}},
            "emit":[
                {"record":{"type":"queue_update","steering":steering,"followUp":follow_up}},
                {"reply":{"success":true,"data":{"disposition":"queued"}}}
            ]
        }));
    }
    steps.push(json!({
        "expect":{"type":"clear_queue"},
        "emit":[{"reply":{"success":true,"data":{"steering":steering,"followUp":follow_up}}}]
    }));
    steps.push(json!({
        "expect":{"type":"abort"},
        "emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]
    }));
    w.expect_case(role, steps);
    input.to_owned()
}

fn error_case(w: &World, role: &str, input: &str, error: &str) -> String {
    w.expect_case(role, vec![json!({
        "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(input)},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":error}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]
    })]);
    input.to_owned()
}

/// What a recipient sees of another agent's send.
fn agent_msg(name: &str, id: &str, text: &str) -> String {
    format!("<agent-message from=\"{name}\" id=\"{id}\">\n{text}\n</agent-message>")
}

impl Client {
    /// Live and mid-turn: the state that holds a capacity slot.
    fn working(&mut self, id: &str) -> Value {
        self.until(id, "mid-turn", |r| {
            r["lifecycle"]["state"] == "running"
                && !matches!(r["status"].as_str(), Some("idle" | "starting"))
        })
    }

    /// A staged tail can show Idle between turns. Witness the final turn's
    /// reply first (its agent_start already made it busy), then wait for Idle
    /// from its settlement before snapshotting the transcript.
    fn idle_after_reply(&mut self, id: &str, reply: &str) {
        assert!(
            wait(|| self
                .messages(id)
                .iter()
                .any(|(kind, text)| { kind == "agent_message_chunk" && text == reply })),
            "{id} did not reach final reply {reply:?}"
        );
        self.idle(id);
    }

    fn user_texts(&mut self, id: &str) -> Vec<String> {
        self.messages(id)
            .into_iter()
            .filter(|(kind, _)| kind == "user_message_chunk")
            .map(|(_, text)| text)
            .collect()
    }

    /// The text of each message entry, as `(kind, text)`.
    fn messages(&mut self, id: &str) -> Vec<(String, String)> {
        self.transcript(id)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| {
                let u = &e["update"];
                let kind = u["sessionUpdate"].as_str()?;
                let text = u["content"]["text"].as_str()?;
                Some((kind.to_owned(), text.to_owned()))
            })
            .collect()
    }
}

/// A prompt that remains active; these tests stop/crash the launch without an RPC abort.
fn busy(w: &World, input: &str) -> String {
    w.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
            "emit":[
                {"reply":{"success":true,"data":{"disposition":"started"}}},
                {"record":{"type":"agent_start"}},
                {"record":prompt_record(input)}
            ]
        })],
    );
    input.to_owned()
}

fn ask(w: &World, role: &str, method: &str, extra: Value) -> String {
    let title = extra["title"].as_str().unwrap_or("Pick one");
    let options = extra["options"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!("red"), json!("blue")]);
    let input = format!("ask {method}: {title}");
    let id = format!("dialog-{}", method);
    let answer = extra["answer"].as_str().unwrap_or("red");
    let mut request = json!({"type":"extension_ui_request","id":id,"method":method,"title":title});
    if !options.is_empty() {
        request["options"] = json!(options);
    }
    for key in ["message", "placeholder", "prefill", "timeout"] {
        if let Some(value) = extra.get(key) {
            request[key] = value.clone();
        }
    }
    let mut steps = vec![json!({
        "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(&input)},
            {"record":request}
        ]
    })];
    if extra["open_tool"] == true {
        steps[0]["emit"]
            .as_array_mut()
            .unwrap()
            .insert(3, json!({"record":{"type":"tool_execution_start","toolCallId":"dialog-tool","toolName":"ask_user","args":{}}}));
    }
    if let Some(gate) = extra["gate"].as_str() {
        steps[0]["emit"].as_array_mut().unwrap().extend([
            json!({"wait":gate}),
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"thanks"}],"usage":{"input":10,"output":2}}}}),
            json!({"record":{"type":"agent_end","messages":[],"willRetry":false}}),
            json!({"record":{"type":"agent_settled","aborted":false}})
        ]);
    }
    if extra["leave_open"] == true {
        // The harness may be killed while this native question is open. The
        // script has no pending response expectation, so EOF is a clean stop.
    } else if let Some(queued) = extra["queued"].as_str() {
        steps.push(json!({
            "expect":{"type":"prompt","message":queued,"streamingBehavior":"followUp"},
            "emit":[
                {"record":{"type":"queue_update","steering":[],"followUp":[queued]}},
                {"reply":{"success":true,"data":{"disposition":"queued"}}}
            ]
        }));
        steps.push(json!({
            "expect":{"type":"clear_queue"},
            "emit":[
                {"record":{"type":"queue_update","steering":[],"followUp":[]}},
                {"reply":{"success":true,"data":{"steering":[],"followUp":[queued]}}}
            ]
        }));
    } else if extra["interrupt"] == true {
        steps.push(json!({
            "expect":{"type":"extension_ui_response","id":id,"cancelled":true},
            "emit":[]
        }));
        steps.push(json!({
            "expect":{"type":"clear_queue"},
            "emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]
        }));
        steps.push(json!({
            "expect":{"type":"abort"},
            "emit":[{"record":{"type":"agent_end","messages":[],"willRetry":false}},
                {"record":{"type":"agent_settled","aborted":true}},
                {"reply":{"success":true}}]
        }));
    } else if extra.get("timeout").is_some() {
        if extra.get("gate").is_none() {
            steps.push(json!({
                "expect":{"type":"extension_ui_response","id":id,"cancelled":true},
                "emit":[{"record":{"type":"agent_end","messages":[],"willRetry":false}},
                    {"record":{"type":"agent_settled","aborted":false}}]
            }));
        }
    } else {
        steps.push(json!({
            "expect":{"type":"extension_ui_response","id":id,"value":answer},
            "emit":[
                {"record":{"type":"message_start","message":{"role":"assistant"}}},
                {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"thanks"}}},
                {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"thanks"}],"usage":{"input":10,"output":2}}}},
                {"record":{"type":"agent_end","messages":[],"willRetry":false}},
                {"record":{"type":"agent_settled","aborted":false}}
            ]
        }));
    }
    w.expect_case(role, steps);
    input
}

fn request_pushes(c: &mut Client, id: &str) -> Vec<String> {
    c.messages(id)
        .into_iter()
        .filter(|(kind, text)| kind == "user_message_chunk" && text.starts_with("<agent-request"))
        .map(|(_, text)| text)
        .collect()
}

fn spawn_error(c: &mut Client, w: &World, name: &str, task: &str, error: &str) -> String {
    error_case(w, "worker", task, error);
    c.id(
        "agents.spawn",
        json!({"role":"worker", "name":name, "cwd":w.path("work"), "task":task}),
    )
}

#[test]
fn dispatch_options_and_config_defaults_reach_every_launch() {
    let mut world = World::new();
    world.config("[defaults]\nmodel = 'provider/config-model'\nthinking = 'high'\ntools = ['read', 'edit']\nmcp = ['linear']\n");
    world.start();
    let mut client = world.client();

    let mut telemetry = common::pi_telemetry();
    telemetry[0]["emit"][0]["reply"]["data"]["model"] =
        json!({"provider":"provider","id":"dispatch-model"});
    world.scripted_role("worker", json!({"reusable":telemetry,"cases":[]}));
    text_case(&world, "hello", "dispatch task done");
    let spawned = client.ok(
        "agents.spawn",
        json!({
            "task": "hello", "role": "worker", "cwd": world.path("work"),
            "model": "provider/dispatch-model"
        }),
    );
    let id = spawned["id"].as_str().unwrap();
    let row = client.idle(id);
    assert_eq!(
        row["model"], "provider/dispatch-model",
        "dispatch beats config"
    );

    let manifest: Value =
        serde_json::from_slice(&fs::read(world.agent_dir(id).join("launch.1.json")).unwrap())
            .unwrap();
    let argv = manifest["argv"].as_array().unwrap();
    let arg = |flag: &str| {
        argv.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str().unwrap())
            .unwrap_or_else(|| panic!("missing {flag} in {argv:?}"))
    };
    assert_eq!(arg("--model"), "provider/dispatch-model");
    assert_eq!(arg("--thinking"), "high");
    assert_eq!(
        arg("--tools"),
        "read,edit,dispatch,send,send_ready,agents,stop,cleanup_plan,remove,wait,result,inbox,answer,board_read,board_post,artifact_publish"
    );
    assert!(argv.windows(2).any(|pair| pair == ["--mcp", "linear"]));
    // Pi discovers the owner's APPEND_SYSTEM.md itself.
    assert!(!argv.iter().any(|arg| arg == "--append-system-prompt"));

    client.ok("agents.stop", json!({"id": id, "mode": "park"}));
    client.ok("agents.resume", json!({"id": id}));
    client.idle(id);
    let relaunched: Value =
        serde_json::from_slice(&fs::read(world.agent_dir(id).join("launch.2.json")).unwrap())
            .unwrap();
    let argv = relaunched["argv"].as_array().unwrap();
    let arg = |flag: &str| {
        argv.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str().unwrap())
            .unwrap_or_else(|| panic!("missing {flag} in {argv:?}"))
    };
    assert_eq!(arg("--model"), "provider/dispatch-model");
    assert_eq!(arg("--thinking"), "high");
    assert_eq!(
        arg("--tools"),
        "read,edit,dispatch,send,send_ready,agents,stop,cleanup_plan,remove,wait,result,inbox,answer,board_read,board_post,artifact_publish"
    );
    assert_eq!(arg("--mcp"), "linear");
}

/// `PI_CODING_AGENT_DIR` follows Pi's `getAgentDir()`: a leading `~/` is
/// HOME-relative and an empty value means the default. The one resolved root
/// feeds the MCP catalog and the launch env.
#[test]
fn pi_agent_dir_tilde_and_empty_follow_pi_for_catalog_and_launch_env() {
    for (value, root) in [("~/custom", "home/custom"), ("", "home/.pi/agent")] {
        let mut world = World::new();
        world
            .extra_env
            .push(("PI_CODING_AGENT_DIR".into(), value.into()));
        let agent_dir = world.path(root);
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(
            agent_dir.join("mcp.json"),
            r#"{"mcpServers":{"global":{"command":"global-server"}}}"#,
        )
        .unwrap();
        // Record the launch environment, then exec the strict scripted Pi peer.
        let script = r#"printf '%s\n' "$PI_CODING_AGENT_DIR" >> "$HOME/pi-agent-dirs"; exec "$0" scripted-pi "$@""#;
        world.start_with_pi(json!(["sh", "-c", script, BIN]));
        let mut client = world.client();

        let catalog = client.ok("mcp.catalog", json!({"cwd": world.path("work")}));
        assert_eq!(catalog[0]["name"], "global", "{value:?}: {catalog}");
        assert_eq!(
            catalog[0]["source"],
            agent_dir.join("mcp.json").to_string_lossy().as_ref()
        );

        text_case(&world, "hello", "agent directory observed");
        let spawned = client.ok(
            "agents.spawn",
            json!({"task": "hello", "role": "worker", "cwd": world.path("work")}),
        );
        let id = spawned["id"].as_str().unwrap();
        client.idle(id);
        let launched = fs::read_to_string(world.path("home/pi-agent-dirs")).unwrap();
        assert_eq!(
            launched.lines().collect::<Vec<_>>(),
            [agent_dir.to_string_lossy().as_ref()],
            "{value:?}"
        );
    }
}

#[test]
fn concurrent_director_ensure_creates_one_idle_shared_session() {
    let mut world = World::new();
    world.start();
    let socket = world.runtime().join("demid.sock");
    let gate = Arc::new(Barrier::new(6));
    let ids = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..6)
            .map(|_| {
                let gate = gate.clone();
                let socket = socket.clone();
                scope.spawn(move || {
                    let mut client = Client::connect(&socket);
                    client.ok(
                        "hello",
                        json!({"client":"cli", "protocolVersion":PROTOCOL_VERSION}),
                    );
                    gate.wait();
                    client.id("director.ensure", json!({}))
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(ids.iter().all(|id| id == &ids[0]), "{ids:?}");
    let mut client = world.client();
    let id = &ids[0];
    let row = client.idle(id);
    assert_eq!(row["role"], "director");
    assert_eq!(row["depth"], 0);
    assert_eq!(row["parentId"], Value::Null);
    assert_eq!(row["workspaceId"], Value::Null);
    let director_dir = world.path("home/data/demi/director");
    assert_eq!(
        row["cwd"],
        fs::canonicalize(&director_dir)
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(
        fs::metadata(&director_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(client.ok("director.ensure", json!({}))["id"], json!(id));
    assert_eq!(
        client
            .ok("agents.list", json!({}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let park = client
        .request("agents.stop", json!({"id":id, "mode":"park"}))
        .unwrap_err();
    assert!(
        park["message"]
            .as_str()
            .unwrap()
            .contains("directors never park"),
        "manual parking must be refused: {park}"
    );
    let manifest: Value =
        serde_json::from_slice(&fs::read(world.agent_dir(id).join("launch.1.json")).unwrap())
            .unwrap();
    assert!(
        manifest["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|key| key == "DEMI_ROLE")
    );
    assert!(
        !world
            .path(&format!("home/data/demi/pi-sessions/{id}/{id}.jsonl"))
            .exists()
    );
    let refused = client.request(
        "agents.spawn",
        json!({"role":"director", "cwd":world.path("work")}),
    );
    assert!(
        refused.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("demi agent director add"),
        "agents.spawn cannot create a director"
    );
}

#[test]
fn a_busy_director_is_not_replaced_or_duplicated() {
    let mut world = World::new();
    world.start();
    let mut client = world.client();
    let director = client.id("director.ensure", json!({}));
    client.idle(&director);
    client.ok(
        "agents.send",
        json!({"id":director, "text":ask(&world, "director", "select", json!({"leave_open":true}))}),
    );
    // The request and the `waiting_input` status are separate events, so a
    // row read between them shows the question with the previous status.
    client.until(&director, "director question", |row| {
        row["openRequests"] == 1 && row["status"] == "waiting_input"
    });
    let refused = client.request("director.new", json!({})).unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("busy or has an open question"),
        "replacement must explain how to proceed: {refused}"
    );
    let rows = client.ok("agents.list", json!({}));
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], director);
    assert_eq!(rows[0]["role"], "director");
}

#[test]
fn spawn_send_stats_and_subscribe_since_a_cursor() {
    let mut w = World::new();
    let mut telemetry = common::pi_telemetry();
    telemetry[2]["emit"][0]["reply"]["data"] = json!({
        "tokens":{"input":10,"output":2,"total":12},"totalMessages":1
    });
    w.scripted_role("worker", json!({"reusable":telemetry,"cases":[]}));
    w.start();
    let mut c = w.client();
    text_case(&w, "hello", "ok: hello");
    let id = c.spawn(&w.path("work"), "hello");
    let row = c.idle(&id);
    assert_eq!(row["name"], "w1");
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "ok: hello".into()))
    );
    // Stats are requested once the turn settles.
    c.until(&id, "usage", |r| r["usage"]["input"].as_u64() > Some(0));

    let cursor = c.transcript(&id)["cursor"].clone();
    let mut sub = w.client();
    sub.ok(
        "events.subscribe",
        json!({"ids": [id], "since": {id.clone(): cursor.clone()}}),
    );
    text_case(&w, "again", "ok: again");
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "again"})),
        "sent"
    );
    let mut seen = Vec::new();
    while seen.len() < 50 {
        let n = sub.note().expect("notification");
        if n["method"] != "event" {
            continue;
        }
        let at = &n["params"]["cursor"];
        let key = |c: &Value| (c["launch"].as_u64(), c["seq"].as_u64(), c["idx"].as_u64());
        assert!(key(at) > key(&cursor), "{at} after {cursor}");
        if let Some(prev) = seen.last() {
            assert!(key(at) > key(prev), "strictly increasing");
        }
        seen.push(at.clone());
        let ev = &n["params"]["event"];
        if ev["type"] == "update" && ev["data"]["content"]["text"] == "ok: again" {
            break;
        }
    }
    // Our prompt was logged as an `i` record just before the run it started.
    let first_seq = seen[0]["seq"].as_u64().unwrap();
    let log = fs::read_to_string(w.agent_dir(&id).join("events.1.log")).unwrap();
    let prompt = log
        .lines()
        .find(|l| l.contains("\ti\t") && l.contains("again"))
        .expect("the prompt is in the log");
    let seq: u64 = prompt.split('\t').next().unwrap().parse().unwrap();
    assert!(seq < first_seq, "{prompt}");
}

#[test]
fn cli_rpc_models_configuration_and_session_controls_use_literal_exchanges() {
    let mut w = World::new();
    let mut reusable = common::pi_telemetry();
    let mut reusable = reusable.as_array_mut().unwrap().clone();
    reusable.remove(0); // get_state changes after the model is configured
    reusable[1]["emit"][0]["reply"]["data"] = json!({
        "tokens":{"input":4,"output":6,"total":10},"totalMessages":3
    });
    let state = |provider: &str, model: &str, thinking: &str, session_name: Option<&str>| {
        let mut data = json!({
            "model":{"provider":provider,"id":model},"thinkingLevel":thinking,
            "isStreaming":false,"isCompacting":false,"pendingMessageCount":0
        });
        if let Some(name) = session_name {
            data["sessionName"] = json!(name);
        }
        json!({"expect":{"type":"get_state"},"emit":[{"reply":{"success":true,"data":data}}]})
    };
    let models = json!({"expect":{"type":"get_available_models"},"emit":[{"reply":{"success":true,"data":{"models":[
        {"provider":"fake","id":"fake-1","name":"Fake 1"},
        {"provider":"fake","id":"fake-2","name":"Fake 2"}
    ]}}}]});
    let thinking_levels = json!({"expect":{"type":"get_available_thinking_levels"},"emit":[{"reply":{"success":true,"data":{"levels":["minimal","high"]}}}]});
    let set_model = json!({"expect":{"type":"set_model","provider":"fake","modelId":"fake-2"},"emit":[{"reply":{"success":true,"data":{"provider":"fake","id":"fake-2","name":"Fake 2"}}}]});
    let set_thinking = json!({"expect":{"type":"set_thinking_level","level":"high"},"emit":[{"reply":{"success":true,"data":{}}}]});
    let set_name = json!({"expect":{"type":"set_session_name","name":"feature"},"emit":[{"reply":{"success":true,"data":{}}}]});
    let initial_state = state("fixture", "wire", "minimal", None);
    let named_state = state("fake", "fake-2", "high", Some("feature"));
    let steps = vec![
        initial_state.clone(),
        common::pi_text_exchange("rpc baseline", "baseline complete"),
        initial_state.clone(), // automatic post-turn worker idle probe
        models,
        thinking_levels,
        initial_state,
        set_model,
        set_thinking,
        state("fake", "fake-2", "high", None),
        set_name,
        named_state.clone(),
        named_state,
        json!({"expect":{"type":"export_html","outputPath":"/tmp/session.html"},"emit":[{"reply":{"success":true,"data":{"path":"/tmp/session.html"}}}]}),
        json!({"expect":{"type":"get_last_assistant_text"},"emit":[{"reply":{"success":true,"data":{"text":"baseline complete"}}}]}),
        json!({"expect":{"type":"compact","customInstructions":"preserve the active plan"},"emit":[{"reply":{"success":true,"data":{"tokensBefore":10,"estimatedTokensAfter":2}}}]}),
    ];
    w.scripted_role("worker", json!({"reusable":reusable,"steps":steps}));
    w.start_with_checks();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "rpc baseline");
    c.idle(&id);

    // Settling invalidates the launch's idle sample. The idle row is not
    // evidence that the worker's periodic probe has made it round trip.
    let journal = w.agent_dir(&id).join("events.1.log");
    assert!(
        wait(|| {
            let Ok(events) = fs::read_to_string(&journal) else {
                return false;
            };
            let Some((records, _)) = events.rsplit_once('\n') else {
                return false;
            };
            let mut post_turn = records
                .lines()
                .filter_map(|line| {
                    let mut fields = line.splitn(4, '\t');
                    let direction = fields.nth(1)?;
                    let record = serde_json::from_str::<Value>(fields.nth(1)?).ok()?;
                    Some((direction, record))
                })
                .skip_while(|(dir, record)| *dir != "o" || record["type"] != "agent_settled")
                .skip(1);
            let Some((_, probe)) =
                post_turn.find(|(dir, r)| *dir == "i" && r["type"] == "get_state")
            else {
                return false;
            };
            probe["id"].is_string()
                && post_turn.any(|(dir, r)| {
                    dir == "o"
                        && r["type"] == "response"
                        && r["command"] == "get_state"
                        && r["id"] == probe["id"]
                        && r["success"] == true
                })
        }),
        "post-turn worker idle probe did not complete in {journal:?}"
    );

    let commands = c.ok("agents.commands", json!({"id":id}));
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["name"] == "compact")
    );
    let models = c.ok("agents.models", json!({"id":id}));
    assert_eq!(models["models"].as_array().unwrap().len(), 2);
    assert_eq!(models["currentModel"], "fixture/wire");
    assert_eq!(models["thinking"], "minimal");
    assert_eq!(
        c.ok(
            "agents.configure",
            json!({"id":id,"model":"fake/fake-2","thinking":"high"})
        ),
        json!({"model":"fake/fake-2","thinking":"high"})
    );
    let stats = c.ok(
        "agents.control",
        json!({"id":id,"action":{"kind":"session_stats"}}),
    );
    assert_eq!(stats["kind"], "session_stats");
    assert_eq!(stats["data"]["tokens"]["total"], 10);
    let name = c.ok(
        "agents.control",
        json!({"id":id,"action":{"kind":"set_session_name","data":{"name":"feature"}}}),
    );
    assert_eq!(
        name,
        json!({"kind":"session_name","data":{"name":"feature"}})
    );
    assert_eq!(
        c.ok(
            "agents.control",
            json!({"id":id,"action":{"kind":"get_session_name"}})
        ),
        name
    );
    assert_eq!(
        c.ok("agents.control", json!({"id":id,"action":{"kind":"export_html","data":{"output_path":"/tmp/session.html"}}})),
        json!({"kind":"exported","data":{"path":"/tmp/session.html"}})
    );
    assert_eq!(
        c.ok(
            "agents.control",
            json!({"id":id,"action":{"kind":"copy_assistant_text"}})
        )["data"]["text"],
        "baseline complete"
    );
    let compacted = c.ok(
        "agents.compact",
        json!({"id":id,"instructions":"preserve the active plan"}),
    );
    assert_eq!(compacted["tokensBefore"], 10);
    assert_eq!(compacted["estimatedTokensAfter"], 2);
}

#[test]
fn scoped_model_queries_follow_the_target_and_never_fall_back() {
    let mut w = World::new();
    text_case(&w, "first agent", "first ready");
    text_case(&w, "second agent", "second ready");
    w.start();
    let mut c = w.client();
    let first = c.spawn_named(&w.path("work"), "first agent", "first");
    let second = c.spawn_named(&w.path("work"), "second agent", "second");
    c.idle(&first);
    c.idle(&second);

    let socket = w.runtime().join("demid.sock");
    let connect = |id: &str| {
        let mut bridge = Client::connect(&socket);
        bridge.ok(
            "hello",
            json!({"client":"bridge","protocolVersion":PROTOCOL_VERSION,"agentId":id}),
        );
        bridge
    };
    let mut first_bridge = connect(&first);
    let mut second_bridge = connect(&second);
    let answer = |bridge: &mut Client, scope: &Value| {
        let ask = bridge.line().expect("scope query on the target bridge");
        assert_eq!(ask["method"], "bridge.modelScope");
        bridge.ok(
            "bridge.modelScopeReply",
            json!({"token":ask["params"]["token"],"scope":scope}),
        );
    };
    std::thread::scope(|s| {
        let first_query =
            s.spawn(|| Client::new(&socket).ok("agents.scopedModels", json!({"id":first})));
        let second_query =
            s.spawn(|| Client::new(&socket).ok("agents.scopedModels", json!({"id":second})));
        let first_scope =
            json!({"models":[{"provider":"fixture","id":"sol"}],"currentModel":"fixture/wire"});
        let second_scope = json!({"models":[]});
        answer(&mut first_bridge, &first_scope);
        answer(&mut second_bridge, &second_scope);
        assert_eq!(first_query.join().unwrap(), first_scope);
        assert_eq!(second_query.join().unwrap(), second_scope);
    });
    // This bridge ignores the new request (as an older bridge would).
    let error = c
        .request("agents.scopedModels", json!({"id":first}))
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("scoped models unavailable")
    );
}

#[test]
fn dynamic_attach_only_command_is_refused_before_a_model_prompt() {
    let mut w = World::new();
    let mut telemetry = common::pi_telemetry();
    telemetry[1]["emit"][0]["reply"]["data"]["commands"] = json!([
        {"name":"panel","description":"requires Pi's TUI","source":"extension"}
    ]);
    w.scripted_role("worker", json!({"reusable":telemetry,"cases":[]}));
    w.start();
    let mut c = w.client();
    text_case(&w, "hello", "ok: hello");
    let id = c.spawn(&w.path("work"), "hello");
    c.idle(&id);

    let error = c
        .request("agents.send", json!({"id": id, "text":"/panel"}))
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("needs Pi's TUI")
    );
    c.idle(&id);
    let log = fs::read_to_string(w.agent_dir(&id).join("events.1.log")).unwrap();
    assert!(log.contains("\"type\":\"get_commands\""), "{log}");
    assert!(
        !log.contains("\"message\":\"/panel\""),
        "attach-only command was sent to the model: {log}"
    );
    assert!(!c.messages(&id).iter().any(|(_, text)| text == "/panel"));
}

#[test]
fn control_only_builtins_are_refused_as_prompts_with_or_without_a_catalog() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    text_case(&w, "hello", "ok: hello");
    let id = c.spawn(&w.path("work"), "hello");
    c.idle(&id);

    // The first send has no cached catalog (daemon preflight); the second
    // runs against the catalog the first one fetched.
    for _ in 0..2 {
        for text in ["/session", "/name feature", "/export /tmp/x.html", "/copy"] {
            let error = c
                .request("agents.send", json!({"id": id, "text": text}))
                .unwrap_err();
            assert!(
                error["message"]
                    .as_str()
                    .unwrap()
                    .contains("is not a prompt"),
                "{text}: {error}"
            );
        }
    }
    c.idle(&id);
    let log = fs::read_to_string(w.agent_dir(&id).join("events.1.log")).unwrap();
    assert!(log.contains("\"type\":\"get_commands\""), "{log}");
    for text in ["/session", "/name feature", "/export", "/copy"] {
        assert!(
            !log.contains(&format!("\"message\":\"{text}")),
            "{text} was sent to the model: {log}"
        );
    }
}

fn routing_gate(world: &World, role: &str, input: &str, output: &str) -> common::PiGate {
    let gate = world.pi_gate(input);
    let mut exchange = common::pi_text_exchange(input, output);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    world.expect_case(role, vec![exchange]);
    gate
}

fn routing_delivery(w: &World, role: &str, message: &str, accepted: &str) {
    let mut exchange = common::pi_text_exchange(message, accepted);
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    w.expect_case(role, vec![exchange]);
}

fn routing_result(
    w: &World,
    role: &str,
    id: &str,
    name: &str,
    turn: u32,
    content: &str,
    accepted: &str,
) {
    let message = format!(
        "<agent-result id=\"{id}\" name=\"{name}\" turn=\"{turn}\" status=\"done\">\n{content}\n</agent-result>"
    );
    routing_delivery(w, role, &message, accepted);
}

#[test]
fn caller_identity_derives_tree_depth_and_message_origin() {
    let mut world = World::new();
    world.start();
    let mut human = world.client();
    let director = human.id("director.ensure", json!({}));
    human.idle(&director);
    let director_row = human.row(&director);
    assert_eq!(director_row["parentId"], Value::Null);
    assert_eq!(director_row["depth"], 0, "a root director is depth zero");

    let root_task = "human root task";
    text_case(&world, root_task, "human task handled");
    let root = human.id(
        "agents.spawn",
        json!({
            "role": "worker", "cwd": world.path("work"),
            "task": root_task, "parentId": director, "origin": "director", "name": "human-root"
        }),
    );
    let root_row = human.idle(&root);
    assert_eq!(
        root_row["parentId"],
        Value::Null,
        "human parent claims are ignored"
    );
    assert_eq!(root_row["depth"], 1);
    let prompt = |id: &str, message: &str| {
        let log = fs::read_to_string(world.agent_dir(id).join("events.1.log")).unwrap();
        let input = log
            .lines()
            .filter(|line| line.contains("\"type\":\"prompt\""))
            .filter_map(|line| {
                let payload = line.splitn(4, '\t').nth(3)?;
                serde_json::from_str::<Value>(payload).ok()
            })
            .find(|value| value["message"] == message)
            .unwrap_or_else(|| panic!("prompt {message:?} missing from {log}"));
        let mut reader = world.client();
        let transcript = reader.transcript(id);
        let update = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["update"])
            .find(|u| u["sessionUpdate"] == "user_message_chunk" && u["content"]["text"] == message)
            .unwrap_or_else(|| panic!("normalized user {message:?} missing from {transcript}"))
            .clone();
        assert_eq!(
            input["_meta"], update["_meta"],
            "logged origin reaches normalized user"
        );
        update
    };
    assert_eq!(prompt(&root, root_task)["_meta"]["demi"]["origin"], "human");

    text_case(&world, "human send", "human send handled");
    human.ok(
        "agents.send",
        json!({"id":root,"text":"human send","origin":"director"}),
    );
    assert!(wait(|| human
        .messages(&root)
        .iter()
        .any(|(_, text)| text == "human send handled")));
    assert_eq!(
        prompt(&root, "human send")["_meta"]["demi"]["origin"],
        "human"
    );

    let mut from_director = world.agent_client(&director);
    let own_worker = from_director.id(
        "agents.spawn",
        json!({"role":"worker","cwd":world.path("work"),"name":"owned-for-send"}),
    );
    human.idle(&own_worker);
    let director_send = agent_msg(
        director_row["name"].as_str().unwrap(),
        &director,
        "director send",
    );
    let send_gate = routing_gate(&world, "worker", &director_send, "director message handled");
    from_director.ok(
        "agents.send",
        json!({"id":own_worker,"text":"director send","origin":"human"}),
    );
    routing_result(
        &world,
        "director",
        &own_worker,
        "owned-for-send",
        1,
        "director message handled",
        "director received send result",
    );
    send_gate.release();
    assert!(wait(|| human
        .messages(&director)
        .iter()
        .any(|(_, text)| text == "director received send result")));
    assert_eq!(
        prompt(&own_worker, &director_send)["_meta"]["demi"]["origin"],
        "director"
    );

    let child_task = "director child task";
    let child_gate = routing_gate(&world, "worker", child_task, "director task handled");
    let child = from_director.id(
        "agents.spawn",
        json!({
            "role":"worker","cwd":world.path("work"),"task":child_task,
            "parentId":root,"origin":"human","name":"director-child"
        }),
    );
    routing_result(
        &world,
        "director",
        &child,
        "director-child",
        1,
        "director task handled",
        "director accepted child task result",
    );
    child_gate.release();
    let child_row = human.idle(&child);
    assert!(wait(|| human
        .messages(&director)
        .iter()
        .any(|(_, t)| t == "director accepted child task result")));
    assert_eq!(child_row["parentId"], director);
    assert_eq!(child_row["depth"], 1);
    assert_eq!(
        prompt(&child, child_task)["_meta"]["demi"]["origin"],
        "director"
    );

    let grandchild_task = "worker grandchild task";
    let grandchild_gate = routing_gate(&world, "worker", grandchild_task, "worker task handled");
    let mut from_child = world.agent_client(&child);
    let grandchild = from_child.id(
        "agents.spawn",
        json!({
            "role":"worker","cwd":world.path("work"),"task":grandchild_task,
            "parentId":director,"origin":"human","name":"worker-grandchild"
        }),
    );
    routing_result(
        &world,
        "worker",
        &grandchild,
        "worker-grandchild",
        1,
        "worker task handled",
        "child accepted worker task result",
    );
    // Settling this child push creates a turn on the parent as well.
    routing_result(
        &world,
        "director",
        &child,
        "director-child",
        2,
        "child accepted worker task result",
        "director accepted relayed task result",
    );
    grandchild_gate.release();
    let grandchild_row = human.idle(&grandchild);
    assert!(wait(|| human
        .messages(&director)
        .iter()
        .any(|(_, t)| t == "director accepted relayed task result")));
    assert_eq!(grandchild_row["parentId"], child);
    assert_eq!(grandchild_row["depth"], 2);
    assert_eq!(
        prompt(&grandchild, grandchild_task)["_meta"]["demi"]["origin"],
        "agent"
    );

    let worker_send = agent_msg("director-child", &child, "worker send");
    text_case(&world, &worker_send, "worker message handled");
    routing_result(
        &world,
        "worker",
        &grandchild,
        "worker-grandchild",
        2,
        "worker message handled",
        "child accepted worker message result",
    );
    routing_result(
        &world,
        "director",
        &child,
        "director-child",
        3,
        "child accepted worker message result",
        "director accepted relayed message result",
    );
    from_child.ok(
        "agents.send",
        json!({"id":grandchild,"text":"worker send","origin":"director"}),
    );
    assert!(wait(|| human
        .messages(&grandchild)
        .iter()
        .any(|(_, text)| text == "worker message handled")));
    assert_eq!(
        prompt(&grandchild, &worker_send)["_meta"]["demi"]["origin"],
        "agent"
    );

    assert!(wait(|| human
        .messages(&director)
        .iter()
        .any(|(_, t)| t == "director accepted relayed message result")));
    // No default depth limit (owner); configured refusal is covered separately.
    let third_task = "third-level task";
    let third_gate = routing_gate(&world, "worker", third_task, "third level result");
    let mut from_grandchild = world.agent_client(&grandchild);
    let third = from_grandchild.id(
        "agents.spawn",
        json!({
            "role":"worker","cwd":world.path("work"),"task":third_task,"name":"third-level"
        }),
    );
    routing_result(
        &world,
        "worker",
        &third,
        "third-level",
        1,
        "third level result",
        "grandchild accepted deepest result",
    );
    routing_result(
        &world,
        "worker",
        &grandchild,
        "worker-grandchild",
        3,
        "grandchild accepted deepest result",
        "child accepted relayed deepest result",
    );
    routing_result(
        &world,
        "director",
        &child,
        "director-child",
        4,
        "child accepted relayed deepest result",
        "director accepted relayed deepest result",
    );
    third_gate.release();
    let third_row = human.idle(&third);
    assert_eq!(third_row["parentId"], grandchild);
    assert_eq!(third_row["depth"], 3);
    assert!(wait(|| human.messages(&director).iter().any(
        |(_, text)| text == "director accepted relayed deepest result"
    )));
    human.idle(&grandchild);

    let tree = human.ok("agents.list", json!({}));
    assert_eq!(tree.as_array().unwrap().len(), 6);
    let before = human.transcript(&grandchild)["entries"].clone();
    world.restart();
    let mut human = world.client();
    assert_eq!(human.row(&grandchild)["lifecycle"]["state"], "interrupted");
    assert_eq!(
        human.transcript(&grandchild)["entries"],
        before,
        "finished-launch disk paging preserves origin without resending"
    );
}

#[test]
fn queued_pi_messages_keep_caller_origins_in_history_across_daemon_restart() {
    let mut w = World::new();
    let gate = w.pi_gate("queued-origin-replay");
    w.start();
    let mut c = w.client();
    let director = c.id("director.ensure", json!({}));
    c.idle(&director);
    let mut creator = w.agent_client(&director);
    let worker = creator.id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work")}),
    );
    c.idle(&worker);
    // A worker may message only its parent and descendants: the target is
    // its child. Hold the active turn while both origins queue work.
    let worker_name = c.row(&worker)["name"].as_str().unwrap().to_owned();
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    let worker_text = agent_msg(&worker_name, &worker, "queued worker follow-up");
    let director_text = agent_msg(&director_name, &director, "queued director steer");
    let input = "target active task";
    w.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(input)},
            {"wait":gate.path()},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"first response"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"first response"}],"usage":{"input":10,"output":2}}}},
            // Pi polls both lanes between model turns in the same outer run.
            // A fresh agent_start could be an unrelated native opener.
            {"record":{"type":"turn_end"}},
            {"record":{"type":"turn_start"}},
            {"record":{"type":"queue_update","steering":[],"followUp":[worker_text]}},
            {"record":prompt_record(&director_text)},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"director follow-up handled"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"director follow-up handled"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"turn_end"}},
            {"record":{"type":"turn_start"}},
            {"record":{"type":"queue_update","steering":[],"followUp":[]}},
            {"record":prompt_record(&worker_text)},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"worker follow-up handled"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"worker follow-up handled"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
        json!({"expect":{"type":"prompt","message":worker_text,"streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":[worker_text]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
        json!({"expect":{"type":"prompt","message":director_text,"streamingBehavior":"steer"},"emit":[
            {"record":{"type":"queue_update","steering":[director_text],"followUp":[worker_text]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
    ]);
    let mut from_worker = w.agent_client(&worker);
    let target = from_worker.spawn(&w.path("work"), input);
    c.working(&target);
    from_worker.ok(
        "agents.send",
        json!({"id":target,"text":"queued worker follow-up","mode":"follow_up"}),
    );
    let mut from_director = w.agent_client(&director);
    from_director.ok(
        "agents.send",
        json!({"id":target,"text":"queued director steer","mode":"steer"}),
    );
    c.ok("agents.stop", json!({"id":worker,"mode":"kill"}));
    gate.release();
    c.idle_after_reply(&target, "worker follow-up handled");
    let transcript = c.transcript(&target);
    let users = transcript["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["update"]["sessionUpdate"] == "user_message_chunk")
        .map(|e| &e["update"])
        .collect::<Vec<_>>();
    assert_eq!(
        users.len(),
        3,
        "no original prompt or queued work is replayed"
    );
    assert_eq!(users[0]["_meta"]["demi"]["origin"], "agent");
    assert_eq!(users[1]["content"]["text"], director_text);
    assert_eq!(users[1]["_meta"]["demi"]["origin"], "director");
    assert_eq!(users[2]["content"]["text"], worker_text);
    assert_eq!(users[2]["_meta"]["demi"]["origin"], "agent");
    assert!(
        c.messages(&target)
            .iter()
            .any(|(_, text)| text == "director follow-up handled")
    );
    assert!(
        c.messages(&target)
            .iter()
            .any(|(_, text)| text == "worker follow-up handled")
    );
    w.restart();
    let mut c = w.client();
    assert_eq!(c.row(&target)["lifecycle"]["state"], "interrupted");
    assert_eq!(
        c.transcript(&target)["entries"],
        transcript["entries"],
        "finished launch keeps its caller origins"
    );
}

#[test]
fn agent_remove_is_limited_to_the_callers_subtree() {
    let mut w = World::new();
    w.start();
    let mut human = w.client();
    let director = ensure_director(&mut human);
    let parent_task = text_case(&w, "parent", "parent handled");
    let parent = human.spawn(&w.path("work"), &parent_task);
    let mut from_director = w.agent_client(&director);
    let sibling = from_director.id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work")}),
    );
    let mut from_parent = w.agent_client(&parent);
    let child = from_parent.id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work")}),
    );
    for id in [&parent, &sibling, &child] {
        human.idle(id);
        human.ok("agents.stop", json!({"id": id, "mode": "kill"}));
        human.until(id, "stopped", |r| r["lifecycle"]["state"] == "stopped");
    }

    for id in [&sibling, &director] {
        let error = from_parent
            .request("agents.remove", json!({"id": id}))
            .unwrap_err();
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("outside your reach"),
            "{error}"
        );
    }
    from_parent.ok("agents.remove", json!({"id": child, "workspace": "keep"}));
    from_director.ok("agents.remove", json!({"id": sibling}));
    let left: Vec<String> = human
        .ok("agents.list", json!({}))
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(left.contains(&parent) && left.contains(&director));
    assert!(!left.contains(&child) && !left.contains(&sibling));
}

#[test]
fn configured_max_depth_is_enforced_before_recording_a_child() {
    let mut world = World::new();
    world.config("[limits]\nmax_depth = 1\n");
    world.start();
    let mut human = world.client();
    let root = human.id(
        "agents.spawn",
        json!({"role": "worker", "cwd": world.path("work"), "name": "root"}),
    );
    assert_eq!(human.row(&root)["depth"], 1);
    let mut worker = world.agent_client(&root);
    let error = worker
        .request(
            "agents.spawn",
            json!({"role": "worker", "cwd": world.path("work"), "task": "too deep"}),
        )
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("maximum dispatch depth 1")
    );
    assert_eq!(
        human.ok("agents.list", json!({})).as_array().unwrap().len(),
        1
    );
}

fn journal_prompts(w: &World, id: &str, launch: u32) -> Vec<String> {
    fs::read_to_string(w.agent_dir(id).join(format!("events.{launch}.log")))
        .unwrap()
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            if fields.nth(1)? != "i" {
                return None;
            }
            let command: Value = serde_json::from_str(fields.nth(1)?).unwrap();
            (command["type"] == "prompt").then(|| command["message"].as_str().unwrap().to_owned())
        })
        .collect()
}

fn interrupted_resume_text(w: &World, row: &Value, id: &str) -> String {
    assert_eq!(row["lifecycle"]["state"], "interrupted");
    let why = row["lifecycle"]["reason"]
        .as_str()
        .and_then(|reason| reason.lines().next())
        .map_or_else(
            || "its process ended".to_owned(),
            |reason| format!("its process ended: {reason}"),
        );
    common::restored_resume_text(w, id, &why)
}

#[test]
fn interrupted_live_inputs_are_not_replayed_on_explicit_resume() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let task = busy(&w, "active before shutdown");
    for (mode, text) in [("followUp", "dead-follow-up"), ("steer", "dead-steer")] {
        w.expect_case(
            "worker",
            vec![json!({
                "expect":{"type":"prompt","message":text,"streamingBehavior":mode},
                "emit":[{"reply":{"success":true,"data":{"disposition":"queued"}}}]
            })],
        );
    }
    let id = c.spawn(&w.path("work"), &task);
    c.working(&id);
    for (mode, text) in [("follow_up", "dead-follow-up"), ("steer", "dead-steer")] {
        c.ok("agents.send", json!({"id":id,"text":text,"mode":mode}));
    }
    assert_eq!(
        journal_prompts(&w, &id, 1),
        [task, "dead-follow-up".into(), "dead-steer".into()]
    );
    w.restart();
    let mut c = w.client();
    let resume = interrupted_resume_text(&w, &c.row(&id), &id);
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
    text_case(&w, &resume, "explicit resume accepted");
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert_eq!(journal_prompts(&w, &id, 2), [resume]);
}

#[test]
fn daemon_crash_kills_headless_pi_and_preserves_partial_history_without_delivery() {
    let mut w = World::new();
    let gate = w.pi_gate("crash with only a partial reply");
    let input = "leave a partial response visible";
    let mut exchange = common::pi_text_exchange(input, "one two three four five six");
    exchange["emit"][4]["record"]["assistantMessageEvent"]["delta"] = json!("one two three");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(5, json!({"wait":gate.path()}));
    w.expect_case("worker", vec![exchange]);
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), input);
    let _hold = gate.wait_for_peer();
    assert!(wait(|| c
        .messages(&id)
        .iter()
        .any(|(_, text)| text == "one two three")));
    let pid = pi_pid(&w, &id, 1);
    let before = c.transcript(&id);
    let before_entries = before["entries"].as_array().unwrap();
    assert!(before_entries.len() >= 2);
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM turn_results")[0][0], 0);
    w.kill_daemon();
    wait_for_child_exit(pid);
    w.start();
    let mut c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
    let after = c.transcript(&id);
    let after_entries = after["entries"].as_array().unwrap();
    assert_eq!(&after_entries[..before_entries.len()], before_entries);
    assert_eq!(after["cursor"]["launch"], before["cursor"]["launch"]);
    assert!(after["cursor"]["seq"].as_u64().unwrap() >= before["cursor"]["seq"].as_u64().unwrap());
    assert!(
        !c.messages(&id)
            .iter()
            .any(|(_, text)| text.contains("four five six"))
    );
    assert_eq!(
        sql(&w, "SELECT COUNT(*) FROM turn_results")[0][0],
        0,
        "a partial result is not delivered"
    );
}

#[test]
fn initial_prompt_consumed_without_receipt_gets_one_continuation_after_crash() {
    let mut w = World::new();
    let original = "initial task without a receipt";
    let gate = w.pi_gate("Pi matched the prompt but did not acknowledge it");
    w.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":original,"streamingBehavior":"steer"},
            "emit":[{"wait":gate.path()}]
        })],
    );
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), original);
    let _hold = gate.wait_for_peer();
    assert_eq!(c.row(&id)["status"], "starting");
    assert_eq!(journal_prompts(&w, &id, 1), [original]);
    let log = fs::read_to_string(w.agent_dir(&id).join("events.1.log")).unwrap();
    assert!(
        !log.contains("\"command\":\"prompt\""),
        "unexpected prompt receipt: {log}"
    );
    let pid = pi_pid(&w, &id, 1);
    w.kill_daemon();
    wait_for_child_exit(pid);
    w.start();
    let mut c = w.client();
    let resume = interrupted_resume_text(&w, &c.row(&id), &id);
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
    text_case(&w, &resume, "continuation received");
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert_eq!(journal_prompts(&w, &id, 2), [resume]);
    assert!(
        c.messages(&id)
            .iter()
            .any(|(_, text)| text == "continuation received")
    );
}

#[test]
fn dead_requests_expire_on_restart_and_answered_requests_stay_closed() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(
        &w.path("work"),
        &ask(&w, "worker", "select", json!({"answer":"blue"})),
    );
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let reqs = c.ok("requests.list", json!({}));
    assert_eq!(reqs.as_array().unwrap().len(), 1, "{reqs}");
    let req_id = reqs[0]["id"].clone();
    let answer = json!({"kind": "elicitation", "response": {"action": "accept", "content": {"answer": "blue"}}});
    c.ok(
        "requests.respond",
        json!({"requestId": req_id, "response": answer}),
    );
    let again = c.request(
        "requests.respond",
        json!({"requestId": req_id, "response": answer}),
    );
    assert!(again.is_err(), "a second answer is refused: {again:?}");
    c.idle(&id);
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "thanks".into()))
    );

    let open_task = ask(
        &w,
        "worker",
        "input",
        json!({"title":"Open before restart", "leave_open":true}),
    );
    c.ok("agents.send", json!({"id":id,"text":open_task}));
    c.until(&id, "second question still open", |row| {
        row["openRequests"] == 1
    });
    let open_id = c.ok("requests.list", json!({"agentId":id}))[0]["id"].clone();
    assert_ne!(open_id, req_id);
    w.restart();
    let mut c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(c.row(&id)["openRequests"], 0);
    assert!(
        c.request(
            "requests.respond",
            json!({"requestId":open_id,"response":answer})
        )
        .is_err()
    );
    assert_eq!(
        c.request(
            "requests.respond",
            json!({"requestId":req_id,"response":answer})
        )
        .unwrap_err()["message"],
        "already answered"
    );
}

#[test]
fn pending_route_for_a_dead_request_is_not_replayed_after_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = ensure_director(&mut c);
    c.idle(&parent);
    c.ok("agents.stop", json!({"id":parent,"mode":"kill"}));
    c.until(&parent, "stopped director", |r| {
        r["lifecycle"]["state"] == "stopped"
    });

    // A stopped parent cannot accept the route yet, leaving it persisted as
    // pending while the child asks its question.
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(
        &w.path("work"),
        &ask(&w, "worker", "select", json!({"leave_open":true})),
    );
    c.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });
    assert!(request_pushes(&mut c, &parent).is_empty());
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );

    w.restart();
    c = w.client();
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "stopped");
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "interrupted");
    assert!(request_pushes(&mut c, &parent).is_empty());
}

fn routing_question(w: &World, c: &mut Client, director: &str, answer: &str) -> (String, Value) {
    let gate = routing_gate(
        w,
        "director",
        "hold director for the open request",
        "director ready for question",
    );
    c.ok(
        "agents.send",
        json!({"id":director,"text":"hold director for the open request"}),
    );
    c.working(director);
    let task = "ask a child question";
    w.expect_case("worker", vec![json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        {"record":{"type":"extension_ui_request","method":"select","id":"child-color","title":"Pick a color","options":["red","blue"]}}
    ]}), json!({"expect":{"type":"extension_ui_response","id":"child-color","value":answer},"emit":[
        {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"child accepted the answer"}]}}},
        {"record":{"type":"agent_end","messages":[],"willRetry":false}},
        {"record":{"type":"agent_settled","aborted":false}}
    ]})]);
    let worker = w.agent_client(director).spawn(&w.path("work"), task);
    c.until(&worker, "child is asking", |r| {
        r["status"] == "waiting_input"
    });
    let request = c.ok("requests.list", json!({"agentId":worker}))[0].clone();
    let name = c.row(&worker)["name"].as_str().unwrap().to_owned();
    let routed = demi_protocol::interaction::RoutedRequest {
        request: serde_json::from_value(request.clone()).unwrap(),
        agent_name: name.clone(),
    };
    let prompt = demi_protocol::envelope::format_requests(&[routed]);
    routing_delivery(w, "director", &prompt, "director received child question");
    routing_result(
        w,
        "director",
        &worker,
        &name,
        1,
        "child accepted the answer",
        "director got completed answer",
    );
    gate.release();
    (worker, request)
}

#[test]
fn child_question_is_pushed_to_its_director_and_answer_closes_owner_inbox() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = ensure_director(&mut c);
    c.idle(&parent);
    let mut director = w.agent_client(&parent);
    let (worker, request) = routing_question(&w, &mut c, &parent, "red");
    let request_id = request["id"].as_str().unwrap().to_owned();
    assert_eq!(request["agentId"], worker);
    assert_eq!(
        director.ok("requests.list", json!({}))[0]["id"],
        request_id,
        "the child request is visible in the parent's native inbox"
    );
    assert!(
        wait(|| request_pushes(&mut c, &parent)
            .iter()
            .any(|text| text.contains(&request_id))),
        "the director did not receive the routed request"
    );
    c.idle(&parent);
    assert_eq!(request_pushes(&mut c, &parent).len(), 1);

    assert!(wait(
        || sql(&w, "SELECT state FROM request_routes")[0][0] == "delivered"
    ));
    let answer =
        json!({"kind":"elicitation", "response":{"action":"accept", "content":{"answer":"red"}}});
    director.ok(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    c.idle(&worker);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    let late = c.request(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    assert_eq!(late.unwrap_err()["message"], "already answered");
    assert!(wait(|| c
        .messages(&parent)
        .iter()
        .any(|(_, text)| text == "director got completed answer")));
    c.idle(&parent);
    w.restart();
    c = w.client();
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(request_pushes(&mut c, &parent).len(), 1);
    assert_eq!(
        c.request(
            "requests.respond",
            json!({"requestId":request_id,"response":answer})
        )
        .unwrap_err()["message"],
        "already answered"
    );
}

#[test]
fn owner_answer_wins_over_parent_answer() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let parent = ensure_director(&mut owner);
    owner.idle(&parent);
    let mut director = w.agent_client(&parent);
    let (worker, request) = routing_question(&w, &mut owner, &parent, "blue");
    let request_id = request["id"].as_str().unwrap().to_owned();
    assert!(wait(|| request_pushes(&mut owner, &parent)
        .iter()
        .any(|text| text.contains(&request_id))));

    let answer =
        json!({"kind":"elicitation", "response":{"action":"accept", "content":{"answer":"blue"}}});
    owner.ok(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    let late = director.request(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    assert_eq!(late.unwrap_err()["message"], "already answered");
    owner.idle(&worker);
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));
}

#[test]
fn concurrent_owner_and_parent_answers_are_serialized_first_wins() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = ensure_director(&mut c);
    c.idle(&parent);
    let (worker, request) = routing_question(&w, &mut c, &parent, "red");
    let request_id = request["id"].as_str().unwrap().to_owned();
    assert!(wait(|| request_pushes(&mut c, &parent)
        .iter()
        .any(|text| text.contains(&request_id))));

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let owner_barrier = barrier.clone();
    let owner_id = request_id.clone();
    let mut owner_client = w.client();
    let owner_join = std::thread::spawn(move || {
        owner_barrier.wait();
        owner_client.request(
            "requests.respond",
            json!({"requestId":owner_id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"red"}}}}),
        )
    });
    let parent_barrier = barrier.clone();
    let parent_id = request_id.clone();
    let mut parent_client = w.agent_client(&parent);
    let parent_join = std::thread::spawn(move || {
        parent_barrier.wait();
        parent_client.request(
            "requests.respond",
            json!({"requestId":parent_id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"red"}}}}),
        )
    });
    let results = [owner_join.join().unwrap(), parent_join.join().unwrap()];
    assert_eq!(
        results.iter().filter(|result| result.is_ok()).count(),
        1,
        "{results:?}"
    );
    let refused: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .collect();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["message"], "already answered");
    c.idle(&worker);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
}

#[test]
fn agent_inbox_lists_only_descendant_requests_and_humans_see_all() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let director_a = ensure_director(&mut owner);
    let running = |task: &str| {
        json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},{"record":{"type":"agent_start"}}
        ]})
    };
    let parent_work = "unrelated subtree parent";
    w.expect_case("director", vec![running(parent_work)]);
    let director_b = owner.id(
        "director.create",
        json!({"name":"other-root", "task":parent_work}),
    );
    owner.working(&director_b);
    // Keep result routing out of this access/scope test, without a fabricated
    // reply to a generated request envelope the test never observes.
    w.expect_case("director", vec![running("keep the other subtree busy")]);
    owner.ok(
        "agents.send",
        json!({"id":director_a,"text":"keep the other subtree busy"}),
    );
    owner.working(&director_a);
    let open = |task: &str, fields: Value| {
        let mut exchange = running(task);
        exchange["emit"]
            .as_array_mut()
            .unwrap()
            .push(json!({"record":fields}));
        w.expect_case("worker", vec![exchange]);
    };
    open(
        "child question",
        json!({"type":"extension_ui_request","id":"descendant-select","method":"select","title":"Pick one","options":["red","blue"]}),
    );
    let mut a = w.agent_client(&director_a);
    let child = a.spawn(&w.path("work"), "child question");
    owner.until(&child, "child question", |r| r["status"] == "waiting_input");
    let mut child_client = w.agent_client(&child);
    open(
        "grandchild question",
        json!({"type":"extension_ui_request","id":"grandchild-confirm","method":"confirm","title":"Continue?","message":"Resume work?"}),
    );
    let grandchild = child_client.spawn(&w.path("work"), "grandchild question");
    owner.until(&grandchild, "grandchild question", |r| {
        r["status"] == "waiting_input"
    });
    let mut b = w.agent_client(&director_b);
    open(
        "unrelated question",
        json!({"type":"extension_ui_request","id":"other-input","method":"input","title":"Which name?"}),
    );
    let unrelated = b.spawn(&w.path("work"), "unrelated question");
    owner.until(&unrelated, "unrelated question", |r| {
        r["status"] == "waiting_input"
    });

    assert_eq!(
        a.ok("requests.list", json!({})).as_array().unwrap().len(),
        2
    );
    assert_eq!(
        a.ok("requests.list", json!({"agentId":child,"subtree":true}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let outside = a.request("requests.list", json!({"agentId":unrelated}));
    assert!(
        outside.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("outside the caller's subtree")
    );
    let outside_answer = a.request(
        "requests.respond",
        json!({"requestId":owner.ok("requests.list", json!({"agentId":unrelated}))[0]["id"],"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"no"}}}}),
    );
    assert!(
        outside_answer.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("outside the caller's subtree")
    );
    // The peer does not reveal a row or request count. Same-tree detail
    // still reveals only descendants' request bodies.
    let detail = a
        .request("agents.get", json!({"id":unrelated}))
        .unwrap_err();
    assert!(
        detail["message"]
            .as_str()
            .unwrap()
            .contains("outside your tree")
    );
    assert_eq!(
        child_client.ok("agents.get", json!({"id":child}))["requests"],
        json!([])
    );
    assert_eq!(
        a.ok("agents.get", json!({"id":grandchild}))["requests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        owner.ok("agents.get", json!({"id":unrelated}))["requests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        b.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );
    assert_eq!(
        owner
            .ok("requests.list", json!({}))
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        owner
            .ok("requests.list", json!({"agentId":unrelated}))
            .as_array()
            .unwrap()
            .len(),
        1,
        "a same-user human can inspect any agent's request"
    );
}

#[test]
fn dialog_timeouts_expire_the_request() {
    let mut w = World::new();
    let gate = w.pi_gate("dialog-timeout");
    w.start();
    let mut c = w.client();
    let id = c.spawn(
        &w.path("work"),
        &ask(
            &w,
            "worker",
            "confirm",
            json!({"timeout":300,"gate":gate.path().to_string_lossy().to_string()}),
        ),
    );
    c.until(&id, "open question", |row| row["openRequests"] == 1);
    c.until(&id, "expired question", |row| {
        row["openRequests"] == 0 && row["status"] == "tool"
    });
    gate.release();
    c.idle(&id);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(c.row(&id)["openRequests"], 0);
}

#[test]
fn park_then_send_relaunches_on_the_same_session() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    text_case(&w, "one", "ok: one");
    let id = c.spawn(&w.path("work"), "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    wait_for_child_exit(pi_pid(&w, &id, 1));

    text_case(&w, "two", "ok: two");
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "two"})),
        "relaunched"
    );
    // The send returns with the row running: idle means its turn settled.
    c.idle(&id);
    let msgs = c.messages(&id);
    for want in ["ok: one", "ok: two"] {
        assert!(
            msgs.contains(&("agent_message_chunk".into(), want.into())),
            "{msgs:?}"
        );
    }
    assert!(w.agent_dir(&id).join("events.2.log").exists());
    let session = w
        .path("home/data/demi/pi-sessions")
        .join(&id)
        .join(format!("{id}.jsonl"));
    for launch in [1, 2] {
        let manifest: Value = serde_json::from_slice(
            &fs::read(w.agent_dir(&id).join(format!("launch.{launch}.json"))).unwrap(),
        )
        .unwrap();
        let argv = manifest["argv"].as_array().unwrap();
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--session", session.to_str().unwrap()])
        );
    }
    assert!(
        !session.exists(),
        "the scripted Pi does not create a real session file"
    );
}

#[test]
fn daemon_passes_configured_rate_limit_patterns_to_pi() {
    let mut w = World::new();
    w.config("[rate_limit]\npatterns = ['custom window']\n");
    w.start();
    let mut c = w.client();

    let custom = spawn_error(
        &mut c,
        &w,
        "configured-limit",
        "custom limit error",
        "CUSTOM WINDOW reached",
    );
    c.until(&custom, "custom rate limit", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });

    let outside_config = spawn_error(
        &mut c,
        &w,
        "outside-configured-limit",
        "default pattern is overridden",
        "429 rate limit",
    );
    let row = c.until(&outside_config, "ordinary error", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
}

#[test]
fn configured_rate_limit_continuations_wait_in_fifo_and_keep_normalized_origin() {
    for action in ["resume", "send"] {
        let mut w = World::new();
        w.config("[limits]\nmax_running = 1\nwriters_per_repo = 1\n[rate_limit]\npatterns = ['custom window']\n");
        let repo = w.init_repo("rate-limit-repo", "seed", "base\n", true);
        let blocker_task = held_case(&w, "worker", "rate-limit capacity blocker", &[]);
        error_case(&w, "worker", "original task", "CUSTOM WINDOW reached");
        let tail_task = busy(&w, "tail task");
        w.start();
        let mut c = w.client();
        let blocker = c.spawn(&w.path("work"), &blocker_task);
        c.working(&blocker);
        let task = "original task";
        let spec = json!({"role":"worker","cwd":repo,"task":task,
            "workspace":{"kind":"isolated","base":"main"}});
        let mut refused = spec.clone();
        refused["noQueue"] = json!(true);
        assert!(
            c.request("agents.spawn", refused).unwrap_err()["message"]
                .as_str()
                .unwrap()
                .contains("no_queue")
        );
        let director = if action == "send" {
            let id = ensure_director(&mut c);
            c.ok("agents.stop", json!({"id":id,"mode":"kill"}));
            c.until(&id, "stopped", |r| r["lifecycle"]["state"] == "stopped");
            Some(id)
        } else {
            None
        };
        let limited = match &director {
            Some(id) => w.agent_client(id).id("agents.spawn", spec),
            None => c.id("agents.spawn", spec),
        };
        let tail = c.spawn(&w.path("work"), &tail_task);
        let planned = c.row(&limited);
        assert_eq!(planned["lifecycle"]["state"], "queued");
        assert!(planned["workspaceId"].is_string());
        assert!(!Path::new(planned["cwd"].as_str().unwrap()).exists());
        assert!(!w.agent_dir(&limited).exists());
        c.ok("agents.stop", json!({"id":blocker,"mode":"park"}));
        c.until(&limited, "rate-limited stop", |r| {
            r["lifecycle"]["state"] == "stopped" && r["lifecycle"]["reason"] == "rate_limited"
        });
        wait_for_child_exit(pi_pid(&w, &limited, 1));
        c.working(&tail);
        assert!(wait(|| sql(
            &w,
            &format!("SELECT stop_intent FROM agents WHERE id = '{limited}'")
        )[0][0]
            .is_null()));
        assert_eq!(c.row(&limited)["lifecycle"]["state"], "stopped");

        let workspace = PathBuf::from(planned["cwd"].as_str().unwrap());
        let followup = "accepted while waiting to continue";
        let reason = "the previous turn stopped on a rate limit";
        let prefix = common::pi_resume_text(&w, &limited, 1, reason);
        let (continued, origin) = if let Some(director) = &director {
            let name = c.row(director)["name"].as_str().unwrap().to_owned();
            (
                format!(
                    "{prefix}\n\n{}",
                    agent_msg(&name, director, "continue after limit")
                ),
                "director",
            )
        } else {
            (prefix, "demi")
        };
        text_case(&w, &continued, "continued after rate limit");
        if let Some(director) = &director {
            assert_eq!(
                w.agent_client(director).ok(
                    "agents.send",
                    json!({"id":limited,"text":"continue after limit"})
                ),
                "queued"
            );
        } else {
            c.ok("agents.resume", json!({"id":limited}));
            assert_eq!(
                c.ok("agents.send", json!({"id":limited,"text":followup})),
                "queued"
            );
            text_case(&w, followup, "handled the queued message");
            fs::write(workspace.join("work.txt"), "recorded before squash\n").unwrap();
            w.jj(&workspace, &["util", "snapshot"]);
            let wc = format!("{}@", c.row(&limited)["jjWorkspace"].as_str().unwrap());
            w.jj(&repo, &["squash", "--from", &wc, "--into", "@"]);
            // Staleness alone no longer refuses an admitted launch. Fail
            // JJ's snapshot for a separate reason to test durable holding.
            w.jj(
                &repo,
                &[
                    "config",
                    "set",
                    "--repo",
                    "snapshot.max-new-file-size",
                    "invalid-size",
                ],
            );
        }
        assert_eq!(c.row(&limited)["lifecycle"]["state"], "queued");
        assert!(!w.agent_dir(&limited).join("launch.2.json").exists());
        w.restart();
        let mut c = w.client();
        assert_eq!(c.row(&tail)["lifecycle"]["state"], "interrupted");
        // A pre-writer refusal changes the lifecycle to Failed: retry cannot
        // rederive the original rate-limit notice, so both prompts must survive.
        if action == "resume" {
            c.until(
                &limited,
                "hold continuation and followup on snapshot error",
                |r| r["lifecycle"]["state"] == "failed" && r["held"] == 2,
            );
            assert!(!w.agent_dir(&limited).join("launch.2.json").exists());
            assert!(workspace.join("work.txt").is_file());
            w.jj(
                &repo,
                &["config", "unset", "--repo", "snapshot.max-new-file-size"],
            );
            c.ok("agents.resume", json!({"id":limited}));
            assert!(!workspace.join("work.txt").exists());
            assert!(wait(|| c
                .user_texts(&limited)
                .last()
                .is_some_and(|p| p == followup)));
        }
        c.idle(&limited);
        let transcript = c.transcript(&limited);
        let users: Vec<_> = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["update"]["sessionUpdate"] == "user_message_chunk")
            .collect();
        if action == "resume" {
            assert_eq!(
                users.len(),
                3,
                "original, preserved continuation, queued input"
            );
            assert_eq!(users[2]["update"]["content"]["text"], followup);
            assert_eq!(users[2]["update"]["_meta"]["demi"]["origin"], "human");
        } else {
            assert_eq!(users.len(), 2, "original task is not replayed");
        }
        assert_eq!(
            users[0]["update"]["_meta"]["demi"]["origin"],
            if director.is_some() {
                "director"
            } else {
                "human"
            }
        );
        assert_eq!(users[1]["update"]["content"]["text"], continued);
        assert_eq!(users[1]["update"]["_meta"]["demi"]["origin"], origin);
        assert!(c.messages(&limited).contains(&(
            "agent_message_chunk".into(),
            "continued after rate limit".into()
        )));
    }
}

#[test]
fn failed_snapshot_on_immediate_send_keeps_only_the_rate_limit_notice_for_retry() {
    let mut w = World::new();
    let repo = w.init_repo("immediate-snapshot-error", "seed", "base\n", true);
    error_case(&w, "worker", "original task", "429 rate limit");
    w.start();
    let mut c = w.client();
    let id = c.id(
        "agents.spawn",
        json!({"role":"worker","cwd":repo,"task":"original task",
        "workspace":{"kind":"isolated","base":"main"}}),
    );
    c.until(&id, "rate limited", |r| {
        r["lifecycle"]["reason"] == "rate_limited"
    });
    wait_for_child_exit(pi_pid(&w, &id, 1));
    let notice = common::pi_resume_text(&w, &id, 1, "the previous turn stopped on a rate limit");
    w.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "snapshot.max-new-file-size",
            "invalid-size",
        ],
    );

    let error = c
        .request("agents.send", json!({"id":id,"text":"refused input"}))
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("snapshot.max-new-file-size")
    );
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
    assert_eq!(c.row(&id)["held"], 1);
    w.jj(
        &repo,
        &["config", "unset", "--repo", "snapshot.max-new-file-size"],
    );
    text_case(&w, &notice, "interruption noted");
    text_case(&w, "replacement input", "retried");
    c.ok("agents.send", json!({"id":id,"text":"replacement input"}));
    assert!(wait(
        || c.user_texts(&id) == ["original task", notice.as_str(), "replacement input"]
    ));
    assert!(c.row(&id).get("held").is_none());
}

#[test]
fn daemon_crash_requires_explicit_resume_all_with_the_interruption_notice() {
    let mut w = World::new();
    let original = "task interrupted in mid-turn";
    w.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":original,"streamingBehavior":"steer"},
            "emit":[
                {"reply":{"success":true,"data":{"disposition":"started"}}},
                {"record":{"type":"agent_start"}},
                {"record":prompt_record(original)}
            ]
        })],
    );
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), original);
    c.working(&id);

    let pid = pi_pid(&w, &id, 1);
    w.kill_daemon();
    wait_for_child_exit(pid);
    w.start();
    let mut c = w.client();
    let resume_text = interrupted_resume_text(&w, &c.row(&id), &id);
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
    assert_eq!(
        c.row(&id)["lifecycle"]["state"],
        "interrupted",
        "never resumed by itself"
    );

    text_case(&w, &resume_text, "resume accepted");
    assert!(w.ok(&["agent", "resume", "--all"]).contains(": resumed"));
    c.idle(&id);
    assert_eq!(journal_prompts(&w, &id, 2), [resume_text]);
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "resume accepted".into()))
    );
}

#[test]
fn wait_returns_typed_deliveries_and_the_rust_rendered_envelopes() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let task = text_case(&w, "produce a wait result", "rendered result");
    let worker = c.spawn(&w.path("work"), &task);
    c.idle(&worker);

    let result = c.ok("agents.wait", json!({"ids":[worker], "timeoutMs":0}));
    let deliveries: Vec<demi_protocol::delivery::Delivery> =
        serde_json::from_value(result["deliveries"].clone()).unwrap();
    let expected = demi_protocol::envelope::format_results(&deliveries);
    assert_eq!(result["renderedResults"], expected);
    assert!(expected.contains("rendered result"));
}

#[test]
fn daemon_refuses_v1_before_registering_agents_or_opening_the_artifact_store() {
    let w = World::new();
    fs::create_dir_all(w.path("home/state/demi")).unwrap();
    // Existing stores are opened for orphan cleanup even when hosting is off.
    let artifacts = w.path("home/data/demi/artifacts/v1/artifacts.sqlite");
    fs::create_dir_all(artifacts.parent().unwrap()).unwrap();
    fs::File::create(&artifacts).unwrap();
    rusqlite::Connection::open(w.path("home/state/demi/demi.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO meta VALUES ('schema_version', '1');",
        )
        .unwrap();
    let mut daemon = w
        .cmd(BIN)
        .arg("daemon")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !wait(|| daemon.try_wait().unwrap().is_some()) {
        let _ = daemon.kill();
        let _ = daemon.wait();
        panic!("daemon did not refuse v1");
    }
    let output = daemon.wait_with_output().unwrap();
    assert!(!output.status.success());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("incompatible registry schema 1"),
        "{diagnostic}"
    );
    assert_eq!(
        sql(&w, "SELECT name FROM sqlite_schema WHERE type='table'"),
        json!([["meta"]])
    );
    assert_eq!(fs::metadata(artifacts).unwrap().len(), 0);
}

#[test]
fn shutdown_works_before_and_after_hello() {
    for greeted in [false, true] {
        let mut w = World::new();
        w.start();
        let mut c = Client::connect(&w.runtime().join("demid.sock"));
        let version = if greeted { PROTOCOL_VERSION } else { 999 };
        let hello = c.request("hello", json!({"client":"cli", "protocolVersion":version}));
        assert_eq!(hello.is_ok(), greeted);
        assert_eq!(c.ok("daemon.shutdown", json!({})), json!({}));
        let mut daemon = w.daemon.take().unwrap();
        assert!(wait(|| daemon.try_wait().unwrap().is_some()));
        assert!(daemon.wait().unwrap().success());
        assert!(!w.runtime().join("demid.sock").exists());
    }
}

#[test]
fn one_daemon_per_user_and_hello_comes_first() {
    let mut w = World::new();
    w.start();
    let mut second = Command::new(BIN);
    second.arg("daemon").stderr(Stdio::piped());
    w.env(&mut second);
    let out = second.output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"));

    let sock = w.runtime().join("demid.sock");
    let mut c = Client::connect(&sock);
    assert_eq!(c.request("agents.list", json!({})).unwrap_err()["code"], 2);
    assert_eq!(
        c.request("hello", json!({"client": "cli", "protocolVersion": 999}))
            .unwrap_err()["code"],
        2
    );
    // Even the immediately preceding wire contract must be refused.
    let previous = PROTOCOL_VERSION - 1;
    let old = c
        .request(
            "hello",
            json!({"client": "cli", "protocolVersion": previous}),
        )
        .unwrap_err();
    assert_eq!(old["code"], 2);
    let advice = old["message"].as_str().unwrap();
    assert!(advice.contains(&format!("protocol {previous} != daemon {PROTOCOL_VERSION}")));
    assert!(advice.contains("matching client or bridge") && advice.contains("docs/guide.md"));
    assert!(!advice.contains("daemon restart"));
    assert_eq!(
        c.request(
            "hello",
            json!({"client": "bridge", "protocolVersion": PROTOCOL_VERSION, "agentId": "unknown-agent"}),
        )
        .unwrap_err()["code"],
        1,
        "caller identities must name an existing agent"
    );
    c.ok(
        "hello",
        json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
    );
    assert_eq!(c.ok("agents.list", json!({})), json!([]));
    let mut tui = Client::connect(&sock);
    let info = tui.ok(
        "hello",
        json!({
            "client": "tui",
            "protocolVersion": PROTOCOL_VERSION,
            "desktopEnvironment": {"display": ":test"}
        }),
    );
    assert_eq!(
        info["notificationSettings"],
        json!({"desktop": true, "bell": true})
    );
    tui.ok(
        "tui.presence",
        json!({"visible": true, "focusedAgentId": "worker"}),
    );
    assert_eq!(
        tui.request("tui.presence", json!({"visible": "invalid"}))
            .unwrap_err()["code"],
        -32602,
        "TUI presence still validates its payload"
    );
    assert_eq!(
        c.request("tui.presence", json!({"visible": true}))
            .unwrap_err()["code"],
        1,
        "non-TUI clients cannot report focus telemetry"
    );
    assert_eq!(c.request("nope", json!({})).unwrap_err()["code"], -32601);
    assert_eq!(
        c.ok("agents.wait", json!({"timeoutMs":0})),
        json!({"deliveries":[], "renderedResults":""})
    );
    assert_eq!(
        c.request("agents.result", json!({})).unwrap_err()["code"],
        -32602
    );
    for legacy in ["deliveries.ack", "requests.ack"] {
        assert_eq!(
            c.request(legacy, json!({"ids":[]})).unwrap_err()["code"],
            -32601,
            "legacy method {legacy} is not served"
        );
    }
    assert_eq!(
        c.request("bridge.ack", json!({"token":"foreign"}))
            .unwrap_err()["code"],
        1,
        "a non-bridge client cannot accept bridge claims"
    );
    for method in [
        "agents.commands",
        "agents.compact",
        "agents.configure",
        "agents.models",
        "agents.control",
    ] {
        assert_eq!(c.request(method, json!({})).unwrap_err()["code"], -32602);
    }
    assert_eq!(
        c.request("mcp.catalog", json!({})).unwrap_err()["code"],
        -32602
    );
    assert_eq!(
        c.request(
            "hello",
            json!({"client": "bridge", "protocolVersion": PROTOCOL_VERSION})
        )
        .unwrap_err()["code"],
        1,
        "a successful hello fixes this connection's caller identity"
    );
    let st = c.ok("daemon.status", json!({}));
    assert_eq!(st["agents"], 0);
    let mode = |p: &Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(mode(&sock), 0o600);
    assert_eq!(mode(&w.runtime()), 0o700);
    assert_eq!(mode(&w.path("home/state/demi")), 0o700);
}

/// A send receipt publishes `thinking` immediately, and interrupt/park are
/// deterministic because each delayed response waits on an explicit gate.
#[test]
fn a_send_reports_running_at_its_receipt_and_an_early_interrupt_settles_it() {
    let mut w = World::new();
    text_case(&w, "one", "one handled");
    let interrupt_gate = w.pi_gate("send-interrupt");
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "one");
    c.idle(&id);
    w.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":"late","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record("late")},
            {"wait":interrupt_gate.path()}
        ]}),
        json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
        json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]})
    ]);
    assert_eq!(c.ok("agents.send", json!({"id":id,"text":"late"})), "sent");
    assert_eq!(c.row(&id)["status"], "thinking");
    c.ok("agents.interrupt", json!({"id":id}));
    interrupt_gate.release();
    c.idle(&id);
    assert!(
        !c.messages(&id)
            .iter()
            .any(|(kind, text)| kind == "agent_message_chunk" && text == "late")
    );

    c.ok("agents.stop", json!({"id":id,"mode":"park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    wait_for_child_exit(pi_pid(&w, &id, 1));
    let relaunch_gate = w.pi_gate("send-relaunch");
    w.scripted_role("worker", json!({"reusable":common::pi_telemetry(),"cases":[[
        {"expect":{"type":"prompt","message":"late","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record("late")},
            {"wait":relaunch_gate.path()},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"late response"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"late response"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}
    ]]}));
    assert_eq!(
        c.ok("agents.send", json!({"id":id,"text":"late"})),
        "relaunched"
    );
    let row = c.row(&id);
    assert_eq!(
        (&row["lifecycle"]["state"], &row["status"]),
        (&json!("running"), &json!("thinking"))
    );
    relaunch_gate.release();
    c.idle(&id);
    assert!(
        c.messages(&id)
            .iter()
            .any(|(kind, text)| kind == "agent_message_chunk" && text == "late response")
    );
}

/// Review finding 3: a launch that fails doesn't block the next one.
#[test]
fn a_failed_relaunch_does_not_block_the_next() {
    let mut w = World::new();
    text_case(&w, "one", "one handled");
    text_case(&w, "three", "three handled");
    w.start();
    let mut c = w.client();
    let dir = w.path("work/gone");
    fs::create_dir(&dir).unwrap();
    let id = c.spawn(&dir, "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    fs::remove_dir(&dir).unwrap();
    assert!(
        c.request("agents.send", json!({"id": id, "text": "two"}))
            .is_err()
    );
    fs::create_dir(&dir).unwrap();
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "three"})),
        "relaunched"
    );
    c.idle(&id);
    assert!(
        w.agent_dir(&id).join("events.3.log").exists(),
        "launch 2 failed, 3 ran"
    );
}

fn key(c: &Value) -> (u64, u64, u64) {
    (
        c["launch"].as_u64().unwrap(),
        c["seq"].as_u64().unwrap(),
        c["idx"].as_u64().unwrap(),
    )
}

fn cursor(launch: u64, seq: u64, idx: u64) -> Value {
    json!({"launch": launch, "seq": seq, "idx": idx})
}

impl Client {
    /// A subscriber whose replay is read until it goes quiet: `(cursor, event)`.
    fn replay(sock: &Path, id: &str, since: Value) -> (Client, Vec<(Value, Value)>) {
        let mut c = Client::connect(sock);
        c.ok(
            "hello",
            json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
        );
        c.ok("events.subscribe", json!({"since": {id: since}}));
        c.r.get_ref()
            .set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        let mut out = Vec::new();
        while let Some(n) = c.note() {
            if n["method"] == "event" && n["params"]["agentId"] == id {
                out.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
            }
        }
        c.r.get_ref().set_read_timeout(Some(WAIT)).unwrap();
        (c, out)
    }

    /// Notifications until one satisfies `f` (which is returned).
    fn note_until(&mut self, f: impl Fn(&Value) -> bool) -> Value {
        loop {
            let n = self.note().expect("notification");
            if f(&n) {
                return n;
            }
        }
    }
}

/// Ticket 16: a cursor older than the ring replays from the logs, across a
/// finished launch into the live one, exactly as the ring would serve it,
/// then continues live without repeats.
#[test]
fn subscribe_since_an_old_cursor_replays_the_logs_then_goes_live() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    text_case(&w, "two", "two handled");
    text_case(&w, "three", "three handled");
    let id = c.spawn(
        &w.path("work"),
        &ask(&w, "worker", "select", json!({"interrupt":true})),
    );
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "two"})),
        "relaunched"
    );
    c.idle(&id);
    let sock = w.runtime().join("demid.sock");
    // Launch 2 is live: the ring serves it from its start; the logs serve all.
    let (_, ring) = Client::replay(&sock, &id, cursor(2, 0, 0));
    let (_, all) = Client::replay(&sock, &id, cursor(0, 0, 0));
    let live: Vec<_> = all
        .iter()
        .filter(|(c, _)| c["launch"] == 2)
        .cloned()
        .collect();
    assert!(!ring.is_empty());
    assert_eq!(ring, live, "ring == log replay");
    assert!(all.windows(2).all(|p| key(&p[0].0) < key(&p[1].0)));
    // The park closed launch 1's dialog with a synthetic close; it is there.
    let closes: Vec<_> = all
        .iter()
        .filter(|(c, e)| c["launch"] == 1 && e["type"] == "interaction_close")
        .collect();
    assert_eq!(closes.len(), 1, "{all:?}");

    let mid = all.len() / 3;
    assert_eq!(all[mid].0["launch"], 1);
    let (mut sub, tail) = Client::replay(&sock, &id, all[mid].0.clone());
    assert_eq!(tail, all[mid + 1..], "no gap, no repeat");
    c.ok("agents.send", json!({"id": id, "text": "three"}));
    let last = key(&tail.last().unwrap().0);
    let n = sub.note_until(|n| {
        n["method"] == "event" && n["params"]["event"]["data"]["content"]["text"] == "three handled"
    });
    assert!(key(&n["params"]["cursor"]) > last);
}

#[test]
fn synthetic_exit_closes_replay_with_the_live_cursors_even_after_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(
        &w.path("work"),
        &ask(
            &w,
            "worker",
            "select",
            json!({"leave_open":true,"open_tool":true}),
        ),
    );
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let since = c.transcript(&id)["cursor"].clone();
    let sock = w.runtime().join("demid.sock");
    let (mut sub, mut live) = Client::replay(&sock, &id, since.clone());
    c.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    loop {
        let n = sub.note().expect("exit closes must be pushed");
        if n["method"] != "event" {
            continue;
        }
        let e = &n["params"]["event"];
        live.push((n["params"]["cursor"].clone(), e.clone()));
        if e["type"] == "interaction_close" {
            break;
        }
    }
    c.until(&id, "stopped", |r| r["lifecycle"]["state"] == "stopped");
    assert!(
        live.iter().any(|(_, e)| e["data"]["status"] == "failed"),
        "open tool also closes"
    );
    assert_eq!(Client::replay(&sock, &id, since.clone()).1, live);
    w.restart();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

/// A single live launch really overflows the 10k ring, then resumes from
/// its start through disk replay (not a truncated in-memory suffix).
#[test]
fn subscribe_replays_a_live_launch_after_the_ring_really_overflows() {
    let mut w = World::new();
    let input = "large scripted turn";
    let mut emit = vec![
        json!({"reply":{"success":true,"data":{"disposition":"started"}}}),
        json!({"record":{"type":"agent_start"}}),
        json!({"record":prompt_record(input)}),
    ];
    for n in 0..1800 {
        let id = format!("tool-{n}");
        let args = json!({"command":"true"});
        emit.push(json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":id,"toolName":"bash"}}}));
        emit.push(json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":{"id":id,"name":"bash","arguments":args}}}}));
        emit.push(json!({"record":{"type":"tool_execution_start","toolCallId":id,"toolName":"bash","args":args}}));
        emit.push(json!({"record":{"type":"tool_execution_end","toolCallId":id,"toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"ok"}]}}}));
    }
    emit.extend([
        json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"done"}}}),
        json!({"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"usage":{"input":10,"output":2}}}}),
        json!({"record":{"type":"agent_end","messages":[],"willRetry":false}}),
        json!({"record":{"type":"agent_settled","aborted":false}}),
    ]);
    w.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":emit
        })],
    );
    w.start();
    let mut c = w.client();
    let spawned = c.ok(
        "agents.spawn",
        json!({"role":"worker", "cwd":w.path("work"),"task":input}),
    );
    let id = spawned["id"].as_str().unwrap();
    c.idle(id);
    let (_, events) = Client::replay(&w.runtime().join("demid.sock"), id, cursor(1, 0, 0));
    assert!(events.len() > 10_000, "more than a ring: {}", events.len());
    assert!(events.windows(2).all(|p| key(&p[0].0) < key(&p[1].0)));
    let user = events
        .iter()
        .find(|(_, e)| e["data"]["sessionUpdate"] == "user_message_chunk")
        .unwrap();
    assert_eq!(
        user.1["data"]["content"]["text"], "large scripted turn",
        "the evicted prefix is present"
    );
    let completed = events
        .iter()
        .filter(|(_, e)| {
            e["data"]["sessionUpdate"] == "tool_call_update" && e["data"]["status"] == "completed"
        })
        .count();
    assert_eq!(
        completed, 1800,
        "every tool completion, including the prefix"
    );
}

/// Ticket 16: when logs are gone the subscriber is told to resync instead of
/// silently missing events; removal and synthetic closes are pushed live.
#[test]
fn pruned_logs_resync_and_closes_and_removals_are_pushed() {
    let mut w = World::new();
    text_case(&w, "one", "initial complete");
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    c.ok(
        "agents.send",
        json!({"id": id, "text": &ask(&w, "worker", "select", json!({"leave_open":true}))}),
    );
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    fs::remove_file(w.agent_dir(&id).join("events.1.log")).unwrap();

    let mut sub = w.client();
    sub.ok(
        "events.subscribe",
        json!({"since": {id.clone(): cursor(1, 1, 0)}}),
    );
    let n = sub.note_until(|n| n["method"] != "row");
    assert_eq!(
        n,
        json!({"jsonrpc": "2.0", "method": "resync", "params": {"id": id}})
    );

    // A kill mid-dialog: the expiry demid synthesizes reaches subscribers.
    c.ok("agents.stop", json!({"id": id, "mode": "kill"}));
    let n = sub.note_until(|n| n["params"]["event"]["type"] == "interaction_close");
    assert_eq!(n["params"]["event"]["data"]["outcome"], "expired");
    let n = sub.note_until(|n| n["method"] == "row");
    assert_eq!(n["params"]["id"], id.as_str());
    c.until(&id, "stopped", |r| r["lifecycle"]["state"] == "stopped");

    c.ok("agents.remove", json!({"id": id}));
    let n = sub.note_until(|n| n["method"] == "row_removed");
    assert_eq!(n["params"]["id"], id.as_str());
}

#[test]
fn a_harness_killed_mid_turn_is_interrupted_with_its_reason_and_send_resumes_it() {
    let mut w = World::new();
    let task = busy(&w, "harness killed mid-turn");
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &task);
    c.working(&id);
    let mut stderr = fs::OpenOptions::new()
        .append(true)
        .open(w.agent_dir(&id).join("stderr.1.log"))
        .unwrap();
    for n in 0..30 {
        writeln!(stderr, "trace line {n}").unwrap();
    }
    writeln!(stderr, "FATAL: out of memory").unwrap();
    kill(Pid::from_raw(pi_pid(&w, &id, 1)), Signal::SIGKILL).unwrap();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    let reason = row["lifecycle"]["reason"].as_str().unwrap();
    assert!(reason.starts_with("killed by SIGKILL\n"), "{reason}");
    assert!(reason.ends_with("FATAL: out of memory"), "{reason}");
    assert_eq!(reason.lines().count(), 21, "headline and a 20-line tail");

    // A send to an agent cut off mid-turn carries the exact resume context.
    let resume = common::pi_resume_text(&w, &id, 1, "its process ended: killed by SIGKILL");
    let continuation = format!("{resume}\n\ncarry on");
    text_case(&w, &continuation, "resumed continuation");
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "carry on"})),
        "relaunched"
    );
    // The send returns with the row running: idle means its turn settled.
    c.idle(&id);
    assert!(c.user_texts(&id).contains(&continuation));
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "resumed continuation".into()))
    );

    // A crash at idle is interrupted too, but nothing was cut off: resume
    // sends no resume message.
    let pid = pi_pid(&w, &id, 2);
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    assert!(
        row["lifecycle"]["reason"]
            .as_str()
            .unwrap()
            .starts_with("killed by SIGKILL")
    );
    c.ok("agents.resume", json!({"id": id}));
    c.idle(&id);
    assert_eq!(
        c.user_texts(&id)
            .iter()
            .filter(|text| text.contains("Demi: your previous turn"))
            .count(),
        1,
        "an idle crash does not add another resume message: {:?}",
        c.user_texts(&id)
    );
}

/// Ticket 18's crash classification and ticket 16's synthetic closes must
/// agree live, from logs, and after restart (no actor for this dead launch).
#[test]
fn crash_reason_and_synthetic_closes_survive_push_replay_and_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(
        &w.path("work"),
        &ask(
            &w,
            "worker",
            "select",
            json!({"leave_open":true,"open_tool":true}),
        ),
    );
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let since = c.transcript(&id)["cursor"].clone();
    let sock = w.runtime().join("demid.sock");
    let (mut sub, mut live) = Client::replay(&sock, &id, since.clone());
    kill(Pid::from_raw(pi_pid(&w, &id, 1)), Signal::SIGKILL).unwrap();
    loop {
        let n = sub.note().expect("crash closes must be pushed");
        if n["method"] == "event" && n["params"]["agentId"] == id {
            live.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
        }
        if n["method"] == "row" && n["params"]["lifecycle"]["state"] == "interrupted" {
            assert_eq!(n["params"]["lifecycle"]["reason"], "killed by SIGKILL");
            break;
        }
    }
    assert!(live.iter().any(|(_, e)| e["data"]["status"] == "failed"));
    assert!(
        live.iter().any(|(_, e)| {
            e["type"] == "interaction_close" && e["data"]["outcome"] == "expired"
        })
    );
    assert_eq!(Client::replay(&sock, &id, since.clone()).1, live);
    w.restart();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

#[test]
fn nonzero_exit_across_restart_resumes_with_context_but_clean_idle_exit_is_exited() {
    let mut w = World::new();
    // Only the test's outer process supplies the OS exit code and stderr.
    // Every RPC, including the final prompt, goes through the strict peer.
    let exit_code = r#"
        IFS= read -r generation < "$XDG_STATE_HOME/demi/agents/$DEMI_AGENT_ID/writer.may-start" || exit 2
        if [ "$generation" != headless-1 ] || [ "${DEMI_TEST_EXIT:-0}" != 7 ]; then
            exec "$0" scripted-pi "$@"
        fi
        "$0" scripted-pi "$@" || exit $?
        printf '%s\n' 'FATAL: fixture startup failed' >&2
        exit 7
    "#;
    let pi = json!(["sh", "-c", exit_code, BIN]);
    w.expect_case("worker", vec![json!({
        "expect":{"type":"prompt","message":"work","streamingBehavior":"steer"},
        "emit":[{"reply":{"success":true,"data":{"disposition":"started"}}}, {"record":{"type":"agent_start"}}],
        "disconnect":true
    })]);
    let mut clean_exit = common::pi_text_exchange("clean idle exit", "settled before disconnect");
    clean_exit["disconnect"] = json!(true);
    w.expect_case("worker", vec![clean_exit]);
    w.start_with_pi(pi.clone());
    let mut c = w.client();
    let id = c.id(
        "agents.spawn",
        json!({"task":"work", "role":"worker", "cwd":w.path("work"), "env":{"DEMI_TEST_EXIT":"7"}}),
    );
    let row = c.until(&id, "nonzero interrupted exit", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    let reason = "exit code 7\nFATAL: fixture startup failed";
    assert_eq!(row["lifecycle"]["reason"], reason);
    w.stop_daemon();
    w.start_with_pi(pi);
    let mut c = w.client();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    assert_eq!(row["lifecycle"]["reason"], reason);
    let resume = interrupted_resume_text(&w, &row, &id);
    text_case(&w, &resume, "resume acknowledged");
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert!(c.user_texts(&id).contains(&resume));
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "resume acknowledged".into()))
    );

    let clean = c.spawn(&w.path("work"), "clean idle exit");
    let row = c.until(&clean, "exited", |r| r["lifecycle"]["state"] == "exited");
    assert_eq!(row["status"], "idle");
}

#[test]
fn interrupt_returns_the_cleared_queue() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    text_case(&w, "parent", "parent ready");
    let parent = c.spawn_named(&w.path("work"), "parent", "lead");
    c.idle(&parent);
    let mut from_parent = w.agent_client(&parent);
    let parent_tag = agent_msg("lead", &parent, "check X\nthen Y");
    let task = held_case(
        &w,
        "worker",
        "interrupt held task",
        &[
            ("later one", true),
            ("later two", true),
            (&parent_tag, true),
        ],
    );
    let id = from_parent.spawn(&w.path("work"), &task);
    let child_name = c.row(&id)["name"].as_str().unwrap().to_owned();
    let aborted_result = format!(
        "<agent-result id=\"{id}\" name=\"{child_name}\" turn=\"1\" status=\"aborted\">\n\n</agent-result>"
    );
    text_case_role_mode(
        &w,
        "worker",
        &aborted_result,
        "interruption received",
        "followUp",
    );
    c.working(&id);
    for text in ["later one", "later two"] {
        c.ok(
            "agents.send",
            json!({"id": id, "text": text, "mode": "follow_up"}),
        );
    }
    // An agent's queued message comes back as its sender and body, not
    // its multi-line envelope.
    from_parent.ok(
        "agents.send",
        json!({"id": id, "text": "check X\nthen Y", "mode": "follow_up"}),
    );
    c.until(&id, "three queued", |r| {
        r["queued"].as_array().is_some_and(|q| q.len() == 3)
    });
    // The merged interrupt API must not disturb pushed event cursors: the
    // clear_queue receipt is driver output, not an indexed AgentEvent.
    let since = c.transcript(&id)["cursor"].clone();
    let sock = w.runtime().join("demid.sock");
    let (mut sub, mut live) = Client::replay(&sock, &id, since.clone());
    let r = c.ok("agents.interrupt", json!({"id": id}));
    assert_eq!(
        r,
        json!({"cleared": ["later one", "later two", "[queued by lead] check X\nthen Y"]})
    );
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    loop {
        let n = sub.note().expect("pushes through park");
        if n["method"] == "event" && n["params"]["agentId"] == id {
            live.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
        }
        if n["method"] == "row" && n["params"]["lifecycle"]["state"] == "parked" {
            break;
        }
    }
    assert!(!live.is_empty());
    assert!(live.windows(2).all(|p| key(&p[0].0) < key(&p[1].0)));
    assert_eq!(Client::replay(&sock, &id, since.clone()).1, live);
    w.restart();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

#[test]
fn oversized_records_end_the_turn_and_replay_bounded() {
    let mut w = World::new();
    let input = "oversized record task";
    let blob = "x".repeat(9 << 20);
    w.expect_case("worker", vec![json!({
        "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(input)},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"done"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":blob}}},
            {"record":{"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":blob}]}],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]
    })]);
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), input);
    c.idle(&id);
    let warnings = |c: &mut Client| {
        let entries = c.transcript(&id)["entries"].clone();
        let all = entries.as_array().unwrap();
        assert!(all.iter().all(|e| e.to_string().len() < 4096), "bounded");
        all.iter()
            .filter(|e| e.to_string().contains("dropped an oversized Pi record"))
            .count()
    };
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "done".into()))
    );
    assert_eq!(warnings(&mut c), 1, "the blob warns; agent_end is silent");
    let log = w.agent_dir(&id).join("events.1.log");
    assert!(
        fs::metadata(&log).unwrap().len() < 1 << 20,
        "never logged whole"
    );
    let text = fs::read_to_string(&log).unwrap();
    assert_eq!(text.matches("\tx\t").count(), 2, "{}", &text[..2000]);

    // Query the same log before explicitly relaunching the interrupted launch.
    let before = c.transcript(&id)["entries"].clone();
    w.restart();
    let mut c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.transcript(&id)["entries"], before);
    text_case(&w, "again", "ok: again");
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    let resumed = c.transcript(&id)["entries"].clone();
    let expected = before.as_array().unwrap();
    assert_eq!(&resumed.as_array().unwrap()[..expected.len()], expected);
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "again"})),
        "sent"
    );
    assert!(wait(|| c
        .messages(&id)
        .contains(&("agent_message_chunk".into(), "ok: again".into()))));
}

#[test]
fn rows_show_the_harness_reported_model_and_thinking_when_none_was_chosen() {
    let mut w = World::new();
    let idle_probe = w.pi_gate("post-turn idle probe before changing thinking");
    let mut reusable = common::pi_telemetry();
    let mut reusable = reusable.as_array_mut().unwrap().clone();
    let initial_state = reusable.remove(0);
    let mut idle_state = initial_state.clone();
    idle_state["emit"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"wait":idle_probe.path()}));
    let high_state = json!({
        "expect":{"type":"get_state"},
        "emit":[{"reply":{"success":true,"data":{
            "model":{"provider":"fixture","id":"wire"},"thinkingLevel":"high",
            "isStreaming":false,"isCompacting":false,"pendingMessageCount":0
        }}}]
    });
    w.scripted_role("worker", json!({"reusable":reusable,"steps":[
        initial_state,
        common::pi_text_exchange("no model chosen", "task done"),
        idle_state,
        {"expect":{"type":"set_thinking_level","level":"high"},"emit":[{"reply":{"success":true,"data":{}}}]},
        high_state
    ]}));
    w.start_with_checks();
    let mut c = w.client();
    let director = c.id("director.ensure", json!({}));
    let worker = c.spawn(&w.path("work"), "no model chosen");
    for id in [&director, &worker] {
        let row = c.until(id, "reported model", |row| row["model"] == "fixture/wire");
        assert_eq!(row["thinking"], "minimal", "{row}");
    }
    // The turn invalidates the launch's idle sample. Observe the periodic
    // probe's reply before issuing the next ordered control request.
    let log = w.agent_dir(&worker).join("events.1.log");
    idle_probe.release();
    assert!(
        wait(|| fs::read_to_string(&log)
            .is_ok_and(|events| events.matches("\"command\":\"get_state\"").count() >= 2)),
        "post-turn idle probe reply was not journaled"
    );
    c.ok(
        "agents.configure",
        json!({"id": worker, "thinking": "high"}),
    );
    c.until(&worker, "reported thinking after configure", |row| {
        row["thinking"] == "high" && row["model"] == "fixture/wire"
    });

    // Restart interrupts each launch; relaunch observes the model afresh.
    w.restart();
    let mut c = w.client();
    let mut relaunched = common::pi_telemetry().as_array().unwrap().clone();
    relaunched[0]["emit"][0]["reply"]["data"]["thinkingLevel"] = json!("high");
    w.scripted_role("worker", json!({"reusable":relaunched,"cases":[]}));
    for (id, thinking) in [(&director, "minimal"), (&worker, "high")] {
        assert_eq!(c.row(id)["lifecycle"]["state"], "interrupted");
        c.ok("agents.resume", json!({"id":id}));
        c.idle(id);
        c.until(id, "reported model after resume", |row| {
            row["model"] == "fixture/wire" && row["thinking"] == thinking
        });
    }
}

#[test]
fn dequeue_refuses_agent_callers_without_changing_the_queue() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let director = ensure_director(&mut owner);
    // An open dialog holds the turn so the queued follow-up cannot drain.
    let task = ask(
        &w,
        "worker",
        "confirm",
        json!({"title":"Continue?","queued":"owner follow-up"}),
    );
    let id = owner.spawn(&w.path("work"), &task);
    owner.until(&id, "open dialog", |row| row["openRequests"] == 1);
    owner.ok(
        "agents.send",
        json!({"id": id, "text": "owner follow-up", "mode": "follow_up"}),
    );
    let row = owner.until(&id, "queued owner follow-up", |row| {
        row["queued"][0]["text"] == "owner follow-up"
    });
    for caller in [&director, &id] {
        let error = w
            .agent_client(caller)
            .request("agents.dequeue", json!({"id": id}))
            .expect_err("agent-attributed dequeue must be refused");
        assert_eq!(error["code"], RpcError::REFUSED, "{error}");
        assert_eq!(
            error["message"],
            "only the owner can dequeue queued messages"
        );
        let after = owner.row(&id);
        assert_eq!(after["queued"], row["queued"]);
        assert_eq!(after["openRequests"], 1);
    }
    let cleared = owner.ok("agents.dequeue", json!({"id": id}));
    assert_eq!(cleared["cleared"], json!(["owner follow-up"]));
    owner.until(&id, "owner cleared the queue", |row| {
        row.get("queued").is_none()
    });
}

#[test]
fn rows_carry_extension_ui_and_the_queue_and_dequeue_keeps_the_turn_running() {
    let mut w = World::new();
    let gate = w.pi_gate("row-queue");
    let input = "long running UI turn";
    text_case(&w, "peer initial", "peer ready");
    w.start();
    let mut c = w.client();
    let peer = c.spawn_named(&w.path("work"), "peer initial", "peer");
    c.idle(&peer);
    let peer_tag = agent_msg("peer", &peer, "peer note");
    w.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(input)},
            {"record":{"type":"extension_ui_request","id":"status","method":"setStatus","statusKey":"mcp","statusText":"2 servers"}},
            {"record":{"type":"extension_ui_request","id":"widget","method":"setWidget","widgetKey":"todo","widgetLines":["- a","- b"],"widgetPlacement":"belowEditor"}},
            {"wait":gate.path()},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"long answer"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"long answer"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"queue_update","steering":[],"followUp":[]}},
            {"record":prompt_record(&peer_tag)},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"peer note received"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"peer note received"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
        json!({"expect":{"type":"prompt","message":"owner afterthought","streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":["owner afterthought"]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
        json!({"expect":{"type":"prompt","message":peer_tag,"streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":["owner afterthought",peer_tag]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
        json!({"expect":{"type":"clear_queue"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":[]}},
            {"reply":{"success":true,"data":{"steering":[],"followUp":["owner afterthought",peer_tag]}}}
        ]}),
        json!({"expect":{"type":"prompt","message":peer_tag,"streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":[peer_tag]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]})
    ]);
    let id = w.agent_client(&peer).spawn(&w.path("work"), input);
    let child_name = c.row(&id)["name"].as_str().unwrap().to_owned();
    let first_result = format!(
        "<agent-result id=\"{id}\" name=\"{child_name}\" turn=\"1\" status=\"done\">\nlong answer\n</agent-result>"
    );
    let second_result = format!(
        "<agent-result id=\"{id}\" name=\"{child_name}\" turn=\"2\" status=\"done\">\npeer note received\n</agent-result>"
    );
    let parent_result = format!("{first_result}\n{second_result}");
    text_case_role_mode(
        &w,
        "worker",
        &parent_result,
        "result acknowledged",
        "followUp",
    );
    let row = c.until(&id, "extension ui on the row", |row| {
        row["extensionStatus"]["mcp"] == "2 servers" && row["widgets"][0]["key"] == "todo"
    });
    assert_eq!(row["widgets"][0]["placement"], "below_editor", "{row}");
    assert_eq!(row["widgets"][0]["lines"], json!(["- a", "- b"]));

    c.ok(
        "agents.send",
        json!({"id":id,"text":"owner afterthought","mode":"follow_up"}),
    );
    let row = c.until(&id, "queued follow-up", |row| {
        row["queued"][0]["text"] == "owner afterthought"
    });
    assert_eq!(row["queued"][0]["followUp"], true, "{row}");
    assert_eq!(row["queued"][0]["origin"], "human", "{row}");
    w.agent_client(&peer).ok(
        "agents.send",
        json!({"id":id,"text":"peer note","mode":"follow_up"}),
    );
    let row = c.until(&id, "peer note queued", |row| {
        row["queued"][1]["text"] == "from peer: peer note" && row["queued"][1]["origin"] == "agent"
    });
    assert_eq!(row["queued"][1]["followUp"], true, "{row}");

    let cleared = c.ok("agents.dequeue", json!({"id":id}));
    assert_eq!(cleared["cleared"], json!(["owner afterthought"]));
    // Pi's queue update can precede the correlated enqueue receipt. That
    // preview has no confirmed origin even when it is the only entry.
    let row = c.until(&id, "only the classified peer note requeued", |row| {
        row["queued"]
            .as_array()
            .is_some_and(|q| q.len() == 1 && q[0]["origin"] == "agent")
    });
    assert_eq!(row["queued"][0]["text"], "from peer: peer note", "{row}");
    assert_eq!(row["queued"][0]["origin"], "agent", "{row}");
    assert_eq!(row["queued"][0]["followUp"], true, "{row}");
    gate.release();
    c.until(&id, "queue emptied", |row| row.get("queued").is_none());
    let row = c.idle(&id);
    assert_eq!(
        row["lifecycle"]["state"], "running",
        "dequeue never interrupts"
    );
    c.idle(&peer);
    let messages = c.messages(&id);
    assert!(
        messages.iter().any(|(_, text)| text == "long answer"),
        "{messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|(_, text)| text.contains("owner afterthought")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|(_, text)| text.contains("peer note")),
        "the requeued follow-up still runs: {messages:?}"
    );

    c.ok("agents.stop", json!({"id":id,"mode":"park"}));
    let row = c.until(&id, "parked", |row| row["lifecycle"]["state"] == "parked");
    assert!(row.get("extensionStatus").is_none(), "{row}");
    assert!(row.get("widgets").is_none(), "{row}");
}

#[test]
fn agent_sends_are_attributed_and_reach_only_parent_and_subtree() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = ensure_director(&mut c);
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    let mut from_director = w.agent_client(&director);
    // Keep this worker mid-turn so descendant results stay held while this
    // case exercises only send/stop/wait authorization and attribution.
    let worker_task = "worker holds a turn";
    w.expect_case("worker",vec![json!({"expect":{"type":"prompt","message":worker_task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},{"record":{"type":"agent_start"}}
    ]})]);
    let worker = from_director.spawn_named(&w.path("work"), worker_task, "impl");
    c.working(&worker);
    let gate = routing_gate(&w, "worker", "sibling initial", "sibling task handled");
    let sibling = from_director.spawn_named(&w.path("work"), "sibling initial", "sibling");
    routing_result(
        &w,
        "director",
        &sibling,
        "sibling",
        1,
        "sibling task handled",
        "director received sibling result",
    );
    gate.release();
    assert!(wait(|| c
        .messages(&director)
        .iter()
        .any(|(_, text)| text == "director received sibling result")));
    let mut from_worker = w.agent_client(&worker);
    let child = from_worker.id(
        "agents.spawn",
        json!({"role":"worker","name":"impl-child","cwd":w.path("work")}),
    );
    c.idle(&child);
    c.idle(&director);
    let refusal = |client: &mut Client, method: &str, params: Value| -> String {
        client.request(method, params).unwrap_err()["message"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // Never itself: send, wait, stop and interrupt all refuse, the director too.
    for (method, params) in [
        ("agents.send", json!({"id": worker, "text": "me?"})),
        ("agents.wait", json!({"ids": [worker], "timeoutMs": 0})),
        ("agents.stop", json!({"id": worker, "mode": "kill"})),
        ("agents.interrupt", json!({"id": worker})),
    ] {
        let message = refusal(&mut from_worker, method, params);
        assert!(message.contains("itself"), "{method}: {message}");
    }
    let message = refusal(
        &mut from_director,
        "agents.send",
        json!({"id": director, "text": "me?"}),
    );
    assert!(message.contains("itself"), "{message}");
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "running");

    // Outside the worker's parent and subtree: refused, but result is readable.
    for (method, params) in [
        ("agents.send", json!({"id": sibling, "text": "hi"})),
        ("agents.wait", json!({"ids": [sibling], "timeoutMs": 0})),
        ("agents.stop", json!({"id": sibling, "mode": "park"})),
        ("agents.interrupt", json!({"id": sibling})),
    ] {
        let message = refusal(&mut from_worker, method, params);
        assert!(
            message.contains("outside your reach"),
            "{method}: {message}"
        );
    }
    let message = refusal(
        &mut from_worker,
        "agents.wait",
        json!({"ids": [director], "timeoutMs": 0}),
    );
    assert!(message.contains("outside your reach"), "{message}");
    assert_eq!(
        from_worker.ok("agents.result", json!({"id": sibling}))["text"],
        "sibling task handled"
    );
    assert_eq!(c.row(&sibling)["lifecycle"]["state"], "running");

    // A worker messages its parent and its child; the recipient sees who sent it.
    let to_director = agent_msg("impl", &worker, "Architecture note: use one renderer.");
    text_case_role(&w, "director", &to_director, "director accepted note");
    from_worker.ok(
        "agents.send",
        json!({"id": director, "text": "Architecture note: use one renderer."}),
    );
    assert!(
        wait(|| c
            .messages(&director)
            .iter()
            .any(|(kind, text)| kind == "user_message_chunk" && *text == to_director)),
        "{:?}",
        c.messages(&director)
    );
    let to_child = agent_msg("impl", &worker, "next step");
    text_case(&w, &to_child, "child accepted next step");
    from_worker.ok("agents.send", json!({"id": child, "text": "next step"}));
    assert!(wait(|| c.messages(&child).iter().any(|(kind, text)| kind
        == "user_message_chunk"
        && text == &to_child)));
    c.idle(&child);
    from_worker.ok("agents.wait", json!({"ids": [child], "timeoutMs": 0}));

    // The director reaches its descendants; the owner's sends stay plain.
    let from_above = agent_msg(&director_name, &director, "from above");
    text_case(&w, &from_above, "child accepted director message");
    from_director.ok("agents.send", json!({"id": child, "text": "from above"}));
    assert!(wait(|| c.messages(&child).iter().any(|(kind, text)| kind
        == "user_message_chunk"
        && text == &from_above)));
    c.idle(&child);
    text_case(&w, "owner words", "owner message handled");
    c.ok("agents.send", json!({"id": child, "text": "owner words"}));
    assert!(wait(|| c.messages(&child).iter().any(|(kind, text)| kind
        == "user_message_chunk"
        && text == "owner words")));
    c.idle(&child);

    // The child may message its parent but never stop or interrupt it
    // (owner, 2026-11-05); the worker may stop its child.
    let mut from_child = w.agent_client(&child);
    for (method, params) in [
        ("agents.stop", json!({"id": worker, "mode": "park"})),
        ("agents.interrupt", json!({"id": worker})),
    ] {
        let message = refusal(&mut from_child, method, params);
        assert!(
            message.contains("outside your reach") && message.contains("only its own descendants"),
            "{method}: {message}"
        );
    }
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "running");
    from_worker.ok("agents.stop", json!({"id": child, "mode": "park"}));
    c.until(&child, "parked", |r| r["lifecycle"]["state"] == "parked");
}

#[test]
fn a_worker_steer_wakes_its_waiting_parent_without_claiming_or_draining_mail() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let parent = ensure_director(&mut owner);
    let mut from_parent = w.agent_client(&parent);
    let child = from_parent.id(
        "agents.spawn",
        json!({"role":"worker","name":"reviewer","cwd":w.path("work")}),
    );
    owner.idle(&child);
    let mut reviewer = w.agent_client(&child);
    let later = agent_msg("reviewer", &child, "later");
    let blocker = agent_msg("reviewer", &child, "need a decision");
    let task = held_case(
        &w,
        "director",
        "supervise",
        &[(&later, true), (&blocker, false)],
    );
    owner.ok("agents.send", json!({"id":parent,"text":task}));
    owner.working(&parent);
    reviewer.ok(
        "agents.send",
        json!({"id":parent,"text":"later","mode":"follow_up"}),
    );
    let empty = json!({"deliveries":[],"renderedResults":""});
    assert_eq!(
        from_parent.ok("agents.wait", json!({"wakeOnSteer":true,"timeoutMs":0})),
        empty,
        "follow-ups must not wake the waiting agent"
    );
    let started = Instant::now();
    let waiter = std::thread::spawn(move || {
        from_parent.ok(
            "agents.wait",
            json!({"ids":[child],"wakeOnSteer":true,"timeoutMs":120_000}),
        )
    });
    reviewer.ok(
        "agents.send",
        json!({"id":parent,"text":"need a decision","mode":"steer"}),
    );
    assert_eq!(
        waiter.join().unwrap(),
        json!({"deliveries":[],"renderedResults":"","agentMessage":true})
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        w.agent_client(&parent)
            .ok("agents.wait", json!({"timeoutMs":0})),
        empty,
        "legacy clients opt out"
    );
    assert_eq!(owner.row(&parent)["queued"].as_array().unwrap().len(), 2);
    owner.ok("agents.interrupt", json!({"id":parent}));
    owner.idle(&parent);
}

#[test]
fn wait_returns_early_when_the_owner_steers_the_waiting_agent() {
    let mut w = World::new();
    let first_gate = w.pi_gate("wait-steer");
    w.start();
    let mut c = w.client();
    let director = ensure_director(&mut c);
    let first_input = "director held for owner steer";
    let owner_steer = "owner: stop and look at this";
    w.expect_case("director", vec![
        json!({"expect":{"type":"prompt","message":first_input,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(first_input)},
            {"wait":first_gate.path()},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"initial run complete"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"initial run complete"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(owner_steer)},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"owner steer handled"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"owner steer handled"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
        json!({"expect":{"type":"prompt","message":owner_steer,"streamingBehavior":"steer"},"emit":[
            {"record":{"type":"queue_update","steering":[owner_steer],"followUp":[]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]})
    ]);
    c.ok("agents.send", json!({"id":director,"text":first_input}));
    c.working(&director);
    let waiter = {
        let mut from_director = w.agent_client(&director);
        std::thread::spawn(move || {
            let began = Instant::now();
            let result = from_director.ok("agents.wait", json!({"timeoutMs":12000}));
            (result, began.elapsed())
        })
    };
    let sent = Instant::now();
    c.ok(
        "agents.send",
        json!({"id":director,"text":owner_steer,"mode":"steer"}),
    );
    let (result, elapsed) = waiter.join().unwrap();
    assert_eq!(
        result,
        json!({"deliveries":[],"renderedResults":"","ownerMessage":true})
    );
    assert!(
        sent.elapsed() < Duration::from_secs(8) && elapsed < Duration::from_secs(10),
        "returned after {elapsed:?}"
    );
    first_gate.release();
    c.idle(&director);

    let second_gate = w.pi_gate("wait-follow-up");
    let second_input = "director held for follow-up timeout";
    let owner_follow = "owner: later";
    w.expect_case("director", vec![
        json!({"expect":{"type":"prompt","message":second_input,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(second_input)},
            {"wait":second_gate.path()},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"follow-up run complete"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"follow-up run complete"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}},
            {"record":{"type":"agent_start"}},
            {"record":prompt_record(owner_follow)},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"follow-up received"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"follow-up received"}],"usage":{"input":10,"output":2}}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
        json!({"expect":{"type":"prompt","message":owner_follow,"streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":[owner_follow]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]})
    ]);
    c.ok("agents.send", json!({"id":director,"text":second_input}));
    c.working(&director);
    c.ok(
        "agents.send",
        json!({"id":director,"text":owner_follow,"mode":"follow_up"}),
    );
    c.until(&director, "follow-up queued", |r| {
        r["queued"][0]["origin"] == "human" && r["queued"][0]["followUp"] == true
    });
    let mut from_director = w.agent_client(&director);
    let started = Instant::now();
    assert_eq!(
        from_director.ok("agents.wait", json!({"timeoutMs":1000})),
        json!({"deliveries":[],"renderedResults":""})
    );
    assert!(started.elapsed() >= Duration::from_millis(900));
    second_gate.release();
    c.idle(&director);
}

fn resume_holder(w: &World, c: &mut Client, id: &str) {
    let resume = interrupted_resume_text(w, &c.row(id), id);
    busy(w, &resume);
    c.ok("agents.resume", json!({"id":id}));
    c.working(id);
}

/// Messages a queued agent held survive `stop`: a later resume (after a
/// daemon restart, too) delivers them after the task, and a later send
/// delivers them ahead of its own text.
#[test]
fn messages_held_by_a_queued_agent_survive_its_stop_and_arrive_after_resume() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    for (input, output) in [
        ("launched task", "launched task handled"),
        ("q1 task", "q1 task handled"),
        ("held for q1", "q1 follow-up handled"),
        ("first", "first queued message handled"),
        ("second", "second queued message handled"),
    ] {
        text_case(&w, input, output);
    }
    let launched = c.spawn(&w.path("work"), "launched task");
    c.idle_after_reply(&launched, "launched task handled");
    c.ok("agents.stop", json!({"id": launched, "mode": "park"}));
    c.until(&launched, "parked", |r| r["lifecycle"]["state"] == "parked");
    let holder_task = busy(&w, "capacity holder for queued restart");
    let holder = c.spawn(&w.path("work"), &holder_task);
    c.working(&holder);

    // Never launched: dispatched, queued, sent to, stopped, resumed.
    let q1 = c.spawn(&w.path("work"), "q1 task");
    assert_eq!(c.row(&q1)["lifecycle"]["state"], "queued");
    assert_eq!(
        c.ok("agents.send", json!({"id": q1, "text": "held for q1"})),
        "queued"
    );
    c.ok("agents.stop", json!({"id": q1, "mode": "park"}));
    assert_eq!(c.row(&q1)["lifecycle"]["state"], "parked");
    // Launched before: a send relaunch queues, is stopped, then sent again.
    assert_eq!(
        c.ok("agents.send", json!({"id": launched, "text": "first"})),
        "queued"
    );
    c.ok("agents.stop", json!({"id": launched, "mode": "kill"}));
    assert_eq!(c.row(&launched)["lifecycle"]["state"], "stopped");

    w.restart();
    let mut c = w.client();
    resume_holder(&w, &mut c, &holder);
    c.ok("agents.resume", json!({"id": q1}));
    assert_eq!(c.row(&q1)["lifecycle"]["state"], "queued");
    assert_eq!(
        c.ok("agents.send", json!({"id": launched, "text": "second"})),
        "queued"
    );
    c.ok("agents.stop", json!({"id": holder, "mode": "kill"}));
    c.idle_after_reply(&q1, "q1 follow-up handled");
    let q1_texts: Vec<String> = c
        .messages(&q1)
        .into_iter()
        .filter(|(kind, _)| kind == "user_message_chunk")
        .map(|(_, text)| text)
        .collect();
    assert_eq!(q1_texts, ["q1 task", "held for q1"], "{q1_texts:?}");
    c.idle_after_reply(&launched, "second queued message handled");
    let launched_texts: Vec<String> = c
        .messages(&launched)
        .into_iter()
        .filter(|(kind, _)| kind == "user_message_chunk")
        .map(|(_, text)| text)
        .collect();
    assert_eq!(
        launched_texts,
        ["launched task", "first", "second"],
        "{launched_texts:?}"
    );
}

/// Agent text starting with `/` stays a command only when it names one of
/// the recipient's commands; a path is wrapped like any message. A target
/// that doesn't exist is unknown, not out of reach.
#[test]
fn agent_messages_wrap_slash_paths_and_unknown_targets_are_unknown() {
    let mut w = World::new();
    text_case(&w, "lead initial", "lead ready");
    w.start();
    let mut c = w.client();
    let lead = c.spawn_named(&w.path("work"), "lead initial", "lead");
    c.idle(&lead);
    let mut from_lead = w.agent_client(&lead);
    let kid = from_lead.id(
        "agents.spawn",
        json!({"role":"worker","name":"kid","cwd":w.path("work")}),
    );
    c.idle(&kid);

    for (turn, (input, output)) in [
        ("/tmp/x does not build", "path received"),
        // A built-in name is never runnable through an agent send.
        ("/name the branch feat-x", "built-in received as text"),
    ]
    .into_iter()
    .enumerate()
    {
        let wrapped = agent_msg("lead", &lead, input);
        text_case(&w, &wrapped, output);
        let received = format!("parent accepted {output}");
        routing_result(
            &w,
            "worker",
            &kid,
            "kid",
            u32::try_from(turn + 1).unwrap(),
            output,
            &received,
        );
        from_lead.ok("agents.send", json!({"id":kid,"text":input}));
        assert!(wait(|| c.messages(&kid).iter().any(|(kind, text)| kind
            == "user_message_chunk"
            && *text == wrapped)));
        assert!(wait(|| c
            .messages(&lead)
            .iter()
            .any(|(_, text)| text == &received)));
        c.idle(&lead);
    }

    let mut from_kid = w.agent_client(&kid);
    let up = agent_msg("kid", &kid, "/etc/y is missing");
    text_case(&w, &up, "slash path received by parent");
    from_kid.ok("agents.send", json!({"id":lead,"text":"/etc/y is missing"}));
    assert!(wait(|| {
        c.messages(&lead)
            .iter()
            .any(|(kind, text)| kind == "user_message_chunk" && *text == up)
    }));

    for (method, params) in [
        ("agents.send", json!({"id":"01NOSUCHAGENT","text":"hi"})),
        ("agents.stop", json!({"id":"01NOSUCHAGENT","mode":"park"})),
        ("agents.interrupt", json!({"id":"01NOSUCHAGENT"})),
        (
            "agents.wait",
            json!({"ids":["01NOSUCHAGENT"],"timeoutMs":0}),
        ),
    ] {
        let error = from_kid.request(method, params).unwrap_err();
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("unknown agent") && !message.contains("reach"),
            "{method}: {message}"
        );
    }
}

/// A worker with children can't be removed: they would be orphaned.
#[test]
fn removing_an_agent_with_children_is_refused_until_they_are_removed() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let lead = c.id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"name":"lead"}),
    );
    c.idle(&lead);
    let kid = w.agent_client(&lead).id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"name":"kid"}),
    );
    c.idle(&kid);
    c.ok("agents.stop", json!({"id": lead, "mode": "kill"}));
    c.ok("agents.stop", json!({"id": kid, "mode": "park"}));
    c.until(&lead, "stopped", |r| r["lifecycle"]["state"] == "stopped");
    c.until(&kid, "parked", |r| r["lifecycle"]["state"] == "parked");
    let error = c.request("agents.remove", json!({"id": lead})).unwrap_err();
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("children (kid)") && message.contains("remove them first"),
        "{message}"
    );
    assert_eq!(c.row(&kid)["parentId"], lead.as_str());
    c.ok("agents.remove", json!({"id": kid}));
    c.ok("agents.remove", json!({"id": lead}));
}

/// A never-launched queued agent that was stopped and is then relaunched by
/// `send` (not `resume`) still gets its original task first, then the
/// messages it held, then the new text.
#[test]
fn a_send_relaunch_of_a_stopped_never_launched_agent_keeps_its_task() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    for (input, output) in [
        ("the original task", "original task handled"),
        ("held note", "held note handled"),
        ("new text", "new text handled"),
        ("second task", "second task handled"),
        ("held two", "held two handled"),
        ("now", "now handled"),
    ] {
        text_case(&w, input, output);
    }
    let holder_task = busy(&w, "capacity holder for stopped queued task");
    let holder = c.spawn(&w.path("work"), &holder_task);
    c.working(&holder);
    let q = c.spawn(&w.path("work"), "the original task");
    assert_eq!(c.row(&q)["lifecycle"]["state"], "queued");
    assert_eq!(
        c.ok("agents.send", json!({"id": q, "text": "held note"})),
        "queued"
    );
    c.ok("agents.stop", json!({"id": q, "mode": "park"}));
    assert_eq!(c.row(&q)["lifecycle"]["state"], "parked");
    // The held message is visible as a count on the row.
    assert_eq!(c.row(&q)["held"], 1, "{}", c.row(&q));
    let q2 = c.spawn(&w.path("work"), "second task");
    assert_eq!(
        c.ok("agents.send", json!({"id": q2, "text": "held two"})),
        "queued"
    );
    c.ok("agents.stop", json!({"id": q2, "mode": "park"}));

    w.restart();
    let mut c = w.client();
    resume_holder(&w, &mut c, &holder);
    assert_eq!(
        c.ok("agents.send", json!({"id": q, "text": "new text"})),
        "queued"
    );
    assert!(c.row(&q)["held"].is_null(), "{}", c.row(&q));
    c.ok("agents.stop", json!({"id": holder, "mode": "kill"}));
    // Each scripted exchange settles separately. Wait for the final answer
    // before sampling idle, then verify every user message exactly once.
    let check_batch = |c: &mut Client, id: &str, last_answer: &str, expected: [&str; 3]| {
        assert!(
            wait(|| c
                .messages(id)
                .iter()
                .any(|(kind, text)| kind == "agent_message_chunk" && text == last_answer)),
            "missing final answer: {last_answer}"
        );
        c.idle(id);
        assert_eq!(c.user_texts(id), expected);
    };
    check_batch(
        &mut c,
        &q,
        "new text handled",
        ["the original task", "held note", "new text"],
    );
    // A free slot: the send relaunches at once, in the same order.
    assert_eq!(
        c.ok("agents.send", json!({"id": q2, "text": "now"})),
        "relaunched"
    );
    check_batch(
        &mut c,
        &q2,
        "now handled",
        ["second task", "held two", "now"],
    );
}
