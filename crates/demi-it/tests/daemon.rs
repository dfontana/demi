//! demid end to end (M1 ticket 06): the real daemon, shim and fake Pi as
//! separate processes under a temporary HOME and runtime dir. No network,
//! no credentials, nothing of the owner's.

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use demi_protocol::PROTOCOL_VERSION;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_demi-it");
const WAIT: Duration = Duration::from_secs(15);

#[test]
fn idle_auto_park_and_send_relaunches_workers_but_not_directors() {
    let mut w = World::new();
    // The director is exempt from max_running, and idle workers hold no slot.
    w.limits(1, 1);
    w.one_minute_auto_park();
    w.start();
    let mut c = w.client();
    let worker = c.spawn(&w.path("work"), "worker finishes and idles");
    c.idle(&worker);
    let director = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&director);
    let beside = c.spawn(&w.path("work"), "admitted beside idle worker");
    c.idle(&beside);

    // The elapsed baseline is intentionally not persisted. After a restart,
    // this worker must get a fresh full minute before it is parked.
    std::thread::sleep(Duration::from_secs(15));
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "running");
    std::thread::sleep(Duration::from_secs(50));
    assert_eq!(
        c.row(&worker)["lifecycle"]["state"],
        "running",
        "restart must reset the idle timer rather than reuse the old baseline"
    );

    let parked = c.until_for(
        &worker,
        "automatic idle park after one configured minute",
        Duration::from_secs(25),
        |row| row["lifecycle"]["state"] == "parked",
    );
    assert_eq!(parked["lifecycle"]["auto"]["idleMinutes"], 1);
    assert_eq!(
        parked["lastActivity"]["summary"],
        "Auto-parked after 1m idle"
    );
    assert!(
        c.messages(&beside)
            .iter()
            .any(|(_, text)| { text == "ok: admitted beside idle worker" })
    );
    assert_eq!(c.row(&director)["lifecycle"]["state"], "running");
    assert_eq!(c.row(&director)["status"], "idle");

    // A send to a parked worker still goes through the shared admission gate.
    let holder = c.spawn(&w.path("work"), &busy());
    c.working(&holder);
    assert_eq!(
        c.ok(
            "agents.send",
            json!({"id":worker,"text":"wake after auto park"})
        ),
        "queued"
    );
    c.ok("agents.stop", json!({"id":holder,"mode":"park"}));
    c.idle(&worker);
    assert!(w.agent_dir(&worker).join("launch.2.json").is_file());
    let worker_messages = c.messages(&worker);
    assert!(
        worker_messages
            .iter()
            .any(|(_, text)| { text == "ok: wake after auto park" })
    );
    assert_eq!(
        worker_messages
            .iter()
            .filter(|(_, text)| text == "worker finishes and idles")
            .count(),
        1,
        "send relaunch must not replay the original task"
    );
    assert_eq!(c.row(&director)["lifecycle"]["state"], "running");
}

#[test]
fn limits_queue_fifo_survives_restart_and_drains_on_park_and_kill() {
    let mut w = World::new();
    w.limits(2, 3);
    w.start();
    let mut c = w.client();
    // Only workers mid-turn hold slots.
    let a = c.spawn(&w.path("work"), &busy());
    let b = c.spawn(&w.path("work"), &busy());
    c.working(&a);
    c.working(&b);
    let third = c.spawn(&w.path("work"), &busy());
    let fourth = c.spawn(&w.path("work"), "fourth");
    for id in [&third, &fourth] {
        assert_eq!(c.row(id)["lifecycle"]["state"], "queued");
        assert!(
            !w.agent_dir(id).exists(),
            "no shim, manifest or launch before admission"
        );
    }
    // A send to a queued agent is held for its admission, not refused.
    assert_eq!(
        c.ok("agents.send", json!({"id":fourth,"text":"jump queue"})),
        "queued"
    );
    assert!(c.call("agents.resume", json!({"id":third})).is_err());
    assert!(c.call("attach.begin", json!({"id":third})).is_err());
    let mut cli = Command::new(BIN);
    w.env(&mut cli);
    let out = cli.arg("ls").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("queued"));

    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert_eq!(c.row(&third)["lifecycle"]["state"], "queued");
    c.ok("agents.stop", json!({"id":a,"mode":"park"}));
    c.working(&third);
    assert_eq!(
        c.row(&fourth)["lifecycle"]["state"],
        "queued",
        "strict FIFO"
    );
    c.ok("agents.stop", json!({"id":b,"mode":"kill"}));
    c.idle(&fourth);
    assert!(wait(|| c.user_texts(&fourth) == ["fourth", "jump queue"]));
}

#[test]
fn limits_no_queue_refuses_without_a_row_and_queued_stop_cancels_intent() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let a = c.spawn(&w.path("work"), &busy());
    c.working(&a);
    let err = c
        .call(
            "agents.spawn",
            json!({"role":"worker","cwd":w.path("work"),"noQueue":true}),
        )
        .unwrap_err();
    assert!(err["message"].as_str().unwrap().contains("no_queue"));
    let mut cli = Command::new(BIN);
    w.env(&mut cli);
    let out = cli
        .args(["dispatch", "--no-queue", "not admitted"])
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
    let next = c.spawn(&w.path("work"), "next");
    c.ok("agents.stop", json!({"id":stopped,"mode":"park"}));
    assert_eq!(c.row(&stopped)["lifecycle"]["state"], "parked");
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    c.ok("agents.stop", json!({"id":a,"mode":"kill"}));
    c.idle(&next);
    assert!(!w.agent_dir(&stopped).exists());
    assert_eq!(c.row(&stopped)["lifecycle"]["state"], "parked");
    c.ok("agents.remove", json!({"id":stopped}));
}

#[test]
fn limits_send_relaunch_queues_its_prompt_durably_and_exit_releases_capacity() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let a = c.spawn(&w.path("work"), "first");
    c.idle(&a);
    c.ok("agents.stop", json!({"id":a,"mode":"park"}));
    let b = c.spawn(&w.path("work"), &busy());
    c.working(&b);
    assert_eq!(
        c.ok("agents.send", json!({"id":a,"text":"saved prompt"})),
        "queued"
    );
    assert_eq!(c.row(&a)["lifecycle"]["state"], "queued");
    assert!(!w.agent_dir(&a).join("launch.2.json").exists());
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    kill(Pid::from_raw(harness_pid(&b)), Signal::SIGKILL).unwrap();
    c.until(&b, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    c.idle(&a);
    assert!(
        c.messages(&a)
            .iter()
            .any(|(_, text)| text == "ok: saved prompt")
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
    let crashed = c.spawn(&w.path("work"), &busy());
    c.working(&crashed);
    let queued = c.spawn(&w.path("work"), "pending explicit dispatch");
    w.kill_daemon();
    kill(Pid::from_raw(harness_pid(&crashed)), Signal::SIGKILL).unwrap();
    assert!(wait(|| w.agent_dir(&crashed).join("exit.1.json").is_file()));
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
    let a = c.spawn(&w.path("work"), &busy());
    c.working(&a);
    let bad = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"), "workspace":{"kind":"isolated"}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let next = c.spawn(&w.path("work"), "after failed workspace");
    assert!(!w.agent_dir(&bad).exists());
    c.ok("agents.stop", json!({"id":a,"mode":"park"}));
    c.until(&bad, "failed workspace", |r| {
        r["lifecycle"]["state"] == "failed"
    });
    c.idle(&next);
}

#[test]
fn limits_resume_all_queues_excess_and_never_auto_resumes_interrupted() {
    let mut w = World::new();
    w.limits(4, 3);
    w.start();
    let mut c = w.client();
    // Every launch's first turn (the task, then the resume message) stays
    // busy, so resumed workers keep their slots.
    let script = w.path("busy.jsonl");
    let turn = json!({"reply":"busy","chunks":1,"delay_ms":600_000});
    fs::write(&script, format!("{turn}\n{turn}\n")).unwrap();
    let ids: Vec<_> = (0..4)
        .map(|n| {
            c.ok(
                "agents.spawn",
                json!({"role":"worker","name":format!("w{n}"),"cwd":w.path("work"),
                    "task":"hello","env":{"DEMI_FAKE_SCRIPT":script}}),
            )["id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    for id in &ids {
        c.working(id);
        kill(Pid::from_raw(harness_pid(id)), Signal::SIGKILL).unwrap();
        c.until(id, "interrupted", |r| {
            r["lifecycle"]["state"] == "interrupted"
        });
    }
    w.kill_daemon();
    w.limits(2, 3);
    w.start();
    let mut c = w.client();
    for id in &ids {
        assert_eq!(c.row(id)["lifecycle"]["state"], "interrupted");
    }
    let mut cli = Command::new(BIN);
    w.env(&mut cli);
    let out = cli.args(["resume", "--all"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.matches(": queued").count(), 2, "{text}");
    let rows = c.ok("agents.list", json!({}));
    assert_eq!(
        rows.as_array()
            .unwrap()
            .iter()
            .filter(|r| r["lifecycle"]["state"] == "running")
            .count(),
        2
    );
    assert_eq!(
        rows.as_array()
            .unwrap()
            .iter()
            .filter(|r| r["lifecycle"]["state"] == "queued")
            .count(),
        2
    );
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
            "--name",
            "external",
            external.to_str().unwrap(),
        ],
    );
    let alias = w.path("work/alias");
    std::os::unix::fs::symlink(&external, &alias).unwrap();
    w.start();
    let mut c = w.client();
    let spawn_writer = |c: &mut Client, cwd: &Path| {
        c.ok("agents.spawn", json!({"role":"worker","cwd":cwd,"task":busy(), "workspace":{"kind":"isolated","base":"@-"}}))["id"].as_str().unwrap().to_owned()
    };
    let a = spawn_writer(&mut c, &repo);
    let first = c.working(&a);
    let reader = c.spawn(&repo, &busy());
    c.working(&reader);
    let other_writer = spawn_writer(&mut c, &other_repo);
    c.working(&other_writer); // a different repo has its own writer allowance
    let b = spawn_writer(&mut c, &alias);
    let join = c.ok("agents.spawn", json!({"role":"worker","cwd":repo,"task":"joined", "workspace":{"kind":"join","workspace_id":first["workspaceId"]}}))["id"].as_str().unwrap().to_owned();
    for id in [&b, &join] {
        let row = c.row(id);
        assert_eq!(row["lifecycle"]["state"], "queued");
        assert!(row.get("workspaceId").is_none());
        assert!(!w.agent_dir(id).exists());
    }
    c.ok("agents.stop", json!({"id":a,"mode":"park"}));
    c.working(&b);
    assert_eq!(c.row(&join)["lifecycle"]["state"], "queued");
    let refused = c
        .call("workspaces.forget", json!({"id":a,"deleteDir":true}))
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
    let parked = c.spawn(&w.path("work"), "park then resume");
    c.idle(&parked);
    c.ok("agents.stop", json!({"id":parked,"mode":"park"}));
    let sock = w.runtime().join("demid.sock");
    let cwd = w.path("work");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(9));
    std::thread::scope(|scope| {
        for n in 0..9 {
            let (sock, cwd, barrier, parked) =
                (sock.clone(), cwd.clone(), barrier.clone(), parked.clone());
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
                    c.spawn(&cwd, &busy());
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
}

#[test]
fn limits_directors_are_exempt_from_capacity_and_never_park() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let worker = c.spawn(&w.path("work"), &busy());
    c.working(&worker);
    // Capacity is full, yet the director is admitted and takes no slot.
    let d = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&d);
    let queued = c.spawn(&w.path("work"), "queued behind the worker");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    let err = c
        .call("agents.stop", json!({"id":d,"mode":"park"}))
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
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    c.ok("agents.stop", json!({"id":worker,"mode":"kill"}));
    c.idle(&queued);
}

#[test]
fn director_new_at_full_capacity_runs_and_leaves_the_queue_alone() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let old = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&old);
    let mut director = w.agent_client(&old);
    let running = director.spawn(&w.path("work"), &busy());
    c.working(&running);
    let queued = director.spawn(&w.path("work"), "queued child");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    let fresh = c.ok("director.new", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(fresh, old);
    assert_eq!(c.row(&old)["lifecycle"]["state"], "stopped");
    c.idle(&fresh);
    assert_eq!(c.row(&fresh)["lifecycle"]["state"], "running");
    // The retired director's stop must not hand its (uncounted) slot over.
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    assert_eq!(c.row(&queued)["parentId"], fresh);
    assert_eq!(c.row(&running)["lifecycle"]["state"], "running");
}

#[test]
fn rate_limited_director_relaunches_on_owner_send_at_full_capacity() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let d = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&d);
    let worker = c.spawn(&w.path("work"), &busy());
    c.working(&worker);
    let queued = c.spawn(&w.path("work"), "queued behind the worker");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    c.ok(
        "agents.send",
        json!({"id":d,"text":fake(json!({"error":"429 rate limit exceeded"}))}),
    );
    c.until(&d, "rate limited", |r| {
        r["lifecycle"]["reason"] == "rate_limited"
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    assert_eq!(
        c.ok("agents.send", json!({"id":d,"text":"owner: carry on"})),
        "relaunched"
    );
    c.idle(&d);
    assert!(
        c.messages(&d)
            .iter()
            .any(|(_, text)| text.ends_with("owner: carry on"))
    );
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
}

#[path = "capacity/mod.rs"]
mod capacity_cases;
#[path = "delivery/mod.rs"]
mod delivery_cases;
#[path = "integration/mod.rs"]
mod integration_cases;
#[path = "mcp/mod.rs"]
mod mcp_cases;

struct World {
    tmp: TempDir,
    daemon: Option<Child>,
    starts: u32,
    /// Extra environment for every daemon and client command.
    extra_env: Vec<(String, String)>,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("home")).unwrap();
        fs::create_dir(tmp.path().join("work")).unwrap();
        fs::write(
            tmp.path().join("jj.toml"),
            "[snapshot]\nauto-update-stale = false\n",
        )
        .unwrap();

        World {
            tmp,
            daemon: None,
            starts: 0,
            extra_env: Vec::new(),
        }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.tmp.path().join(p)
    }

    fn runtime(&self) -> PathBuf {
        self.path("rt")
    }

    fn env(&self, c: &mut Command) {
        let home = self.path("home");
        c.current_dir(self.path("work"))
            .env_clear()
            .env("JJ_CONFIG", self.path("jj.toml"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("DEMI_RUNTIME_DIR", self.runtime())
            .env("DEMI_SHIM_COMMAND", json!([BIN, "shim"]).to_string())
            .env("DEMI_PI_COMMAND", json!([BIN, "fake-pi"]).to_string())
            .env("DEMI_FAKE_COMPACT_DELAY_MS", "300");
        c.envs(self.extra_env.iter().map(|(k, v)| (k, v)));
    }

    fn limits(&self, running: u32, writers: u32) {
        let dir = self.path("home/config/demi");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.toml"),
            format!("[limits]\nmax_running = {running}\nwriters_per_repo = {writers}\n"),
        )
        .unwrap();
    }

    fn jj(&self, dir: &Path, args: &[&str]) {
        let mut c = Command::new("jj");
        self.env(&mut c);
        let out = c
            .current_dir(dir)
            .args(args)
            .args([
                "--config",
                "snapshot.auto-update-stale=false",
                "--config",
                "user.name=Demi test",
                "--config",
                "user.email=demi@example.invalid",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "jj {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo(&self, name: &str) -> PathBuf {
        let repo = self.path(&format!("work/{name}"));
        self.jj(
            &self.path("work"),
            &["git", "init", "--colocate", repo.to_str().unwrap()],
        );
        fs::write(repo.join("seed"), "base\n").unwrap();
        self.jj(&repo, &["commit", "-m", "base"]);
        repo
    }

    fn one_minute_auto_park(&self) {
        let path = self.path("home/config/demi/config.toml");
        let mut config = fs::read_to_string(&path).unwrap_or_default();
        if !config.is_empty() {
            config.push('\n');
        }
        config.push_str("[park]\nidle_minutes = 1\n");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, config).unwrap();
    }

    fn start(&mut self) {
        self.start_with_pi(json!([BIN, "fake-pi"]));
    }

    fn start_with_pi(&mut self, command: Value) {
        self.starts += 1;
        let log = fs::File::create(self.path(&format!("demid.{}.log", self.starts))).unwrap();
        let mut c = Command::new(BIN);
        c.arg("daemon").stdin(Stdio::null()).stderr(log);
        self.env(&mut c);
        c.env("DEMI_PI_COMMAND", command.to_string());
        self.daemon = Some(c.spawn().unwrap());
        let sock = self.runtime().join("demid.sock");
        assert!(
            wait(|| UnixStream::connect(&sock).is_ok()),
            "daemon did not start: {}",
            self.daemon_log()
        );
    }

    fn daemon_log(&self) -> String {
        (1..=self.starts)
            .map(|n| fs::read_to_string(self.path(&format!("demid.{n}.log"))).unwrap_or_default())
            .collect()
    }

    /// `kill -9`: no cleanup at all.
    fn kill_daemon(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            d.kill().unwrap();
            d.wait().unwrap();
        }
    }

    fn client(&self) -> Client {
        let mut c = Client::connect(&self.runtime().join("demid.sock"));
        c.call(
            "hello",
            json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
        )
        .unwrap();
        c
    }

    fn agent_client(&self, agent_id: &str) -> Client {
        let mut c = Client::connect(&self.runtime().join("demid.sock"));
        c.call(
            "hello",
            json!({
                "client": "bridge",
                "protocolVersion": PROTOCOL_VERSION,
                "agentId": agent_id,
            }),
        )
        .unwrap();
        c
    }

    fn agent_dir(&self, id: &str) -> PathBuf {
        self.path("home/state/demi/agents").join(id)
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.kill_daemon();
        // Shims and fakes carry the temp path in their arguments.
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.tmp.path())
            .status();
    }
}

/// What a recipient sees of another agent's send (DESIGN §5).
fn agent_msg(name: &str, id: &str, text: &str) -> String {
    format!("<agent-message from=\"{name}\" id=\"{id}\">\n{text}\n</agent-message>")
}

fn wait(f: impl FnMut() -> bool) -> bool {
    wait_for(WAIT, f)
}

fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    f()
}

struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    next: u64,
    notes: VecDeque<Value>,
}

impl Client {
    fn connect(sock: &Path) -> Client {
        let s = UnixStream::connect(sock).unwrap();
        s.set_read_timeout(Some(WAIT)).unwrap();
        Client {
            w: s.try_clone().unwrap(),
            r: BufReader::new(s),
            next: 0,
            notes: VecDeque::new(),
        }
    }

    fn line(&mut self) -> Option<Value> {
        let mut buf = String::new();
        match self.r.read_line(&mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&buf).unwrap()),
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next += 1;
        let id = self.next;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.w.write_all(format!("{req}\n").as_bytes()).unwrap();
        loop {
            let v = self.line().expect("response");
            if v["id"] == id {
                return match v.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(v["result"].clone()),
                };
            }
            self.notes.push_back(v);
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params)
            .unwrap_or_else(|e| panic!("{method}: {e}"))
    }

    fn note(&mut self) -> Option<Value> {
        self.notes.pop_front().or_else(|| self.line())
    }

    fn get(&mut self, id: &str) -> Value {
        self.ok("agents.get", json!({"id": id}))
    }

    fn row(&mut self, id: &str) -> Value {
        self.get(id)["row"].clone()
    }

    fn until(&mut self, id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        self.until_for(id, what, WAIT, f)
    }

    fn until_for(
        &mut self,
        id: &str,
        what: &str,
        timeout: Duration,
        f: impl Fn(&Value) -> bool,
    ) -> Value {
        let mut last = Value::Null;
        let hit = wait_for(timeout, || {
            last = self.row(id);
            f(&last)
        });
        assert!(hit, "{what}: last row {last}");
        last
    }

    fn idle(&mut self, id: &str) -> Value {
        self.until(id, "idle", |r| {
            r["lifecycle"]["state"] == "running" && r["status"] == "idle"
        })
    }

    /// Live and mid-turn: the state that holds a capacity slot.
    fn working(&mut self, id: &str) -> Value {
        self.until(id, "mid-turn", |r| {
            r["lifecycle"]["state"] == "running"
                && !matches!(r["status"].as_str(), Some("idle" | "starting"))
        })
    }

    fn user_texts(&mut self, id: &str) -> Vec<String> {
        self.messages(id)
            .into_iter()
            .filter(|(kind, _)| kind == "user_message_chunk")
            .map(|(_, text)| text)
            .collect()
    }

    fn spawn(&mut self, cwd: &Path, task: &str) -> String {
        let r = self.ok(
            "agents.spawn",
            json!({"task": task, "role": "worker", "cwd": cwd}),
        );
        r["id"].as_str().unwrap().to_owned()
    }

    fn transcript(&mut self, id: &str) -> Value {
        self.ok("transcript.get", json!({"id": id}))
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

fn fake(turn: Value) -> String {
    format!("fake:{turn}")
}

/// A turn that stays busy (holding a capacity slot) until stopped.
fn busy() -> String {
    slow("busy", 1, 600_000)
}

/// A reply streamed in `chunks` pieces, `ms` apart.
fn slow(reply: &str, chunks: usize, ms: u64) -> String {
    fake(json!({"reply": reply, "chunks": chunks, "delay_ms": ms}))
}

fn ask(method: &str, extra: Value) -> String {
    let mut a = json!({"method": method, "title": "Pick one", "options": ["red", "blue"]});
    for (k, v) in extra.as_object().unwrap() {
        a[k] = v.clone();
    }
    fake(
        json!({"tools": [{"name": "ask_user_question", "args": {}, "result": "answered", "ask": a}],
        "reply": "thanks"}),
    )
}

fn spawn_director(c: &mut Client, _w: &World, _name: &str) -> String {
    let id = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&id);
    id
}

fn request_pushes(c: &mut Client, id: &str) -> Vec<String> {
    c.messages(id)
        .into_iter()
        .filter(|(kind, text)| kind == "user_message_chunk" && text.starts_with("<agent-request"))
        .map(|(_, text)| text)
        .collect()
}

fn spawn_script(c: &mut Client, w: &World, name: &str, task: &str, turn: Value) -> String {
    let script = w.path(&format!("{name}.jsonl"));
    fs::write(&script, format!("{turn}\n")).unwrap();
    let result = c.ok(
        "agents.spawn",
        json!({"role":"worker", "name":name, "cwd":w.path("work"), "task":task,
            "env":{"DEMI_FAKE_SCRIPT":script}}),
    );
    result["id"].as_str().unwrap().to_owned()
}

#[test]
fn dispatch_options_and_config_defaults_reach_every_launch() {
    let mut world = World::new();
    fs::create_dir_all(world.path("home/config/demi")).unwrap();
    fs::write(
        world.path("home/config/demi/config.toml"),
        "[defaults]\nmodel = 'provider/config-model'\nthinking = 'high'\ntools = ['read', 'edit']\nmcp = ['linear']\n",
    )
    .unwrap();
    world.start();
    let mut client = world.client();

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
        "read,edit,dispatch,send,agents,stop,remove,wait,result,inbox,answer"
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
        "read,edit,dispatch,send,agents,stop,remove,wait,result,inbox,answer"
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
        // Record the agent directory each Pi launch receives, then run the fake.
        let script = r#"printf '%s\n' "$PI_CODING_AGENT_DIR" >> "$HOME/pi-agent-dirs"; exec "$0" fake-pi "$@""#;
        world.start_with_pi(json!(["sh", "-c", script, BIN]));
        let mut client = world.client();

        let catalog = client.ok("mcp.catalog", json!({"cwd": world.path("work")}));
        assert_eq!(catalog[0]["name"], "global", "{value:?}: {catalog}");
        assert_eq!(
            catalog[0]["source"],
            agent_dir.join("mcp.json").to_string_lossy().as_ref()
        );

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
fn configured_rate_limit_continuations_wait_in_fifo_and_keep_normalized_origin() {
    for action in ["resume", "send"] {
        let mut w = World::new();
        let repo = w.repo("repo");
        let config = w.path("home/config/demi/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "[limits]\nmax_running = 1\nwriters_per_repo = 1\n[rate_limit]\npatterns = ['custom window']\n[defaults]\nmodel = 'provider/default-model'\n").unwrap();
        let script = w.path("rate-limit.jsonl");
        fs::write(&script, "{\"error\":\"CUSTOM WINDOW reached\"}\n").unwrap();
        w.start();
        let mut c = w.client();
        let blocker = c.spawn(&repo, &busy());
        c.working(&blocker);
        let spec = json!({"role":"worker", "cwd":repo, "task":"original task",
            "model":"provider/dispatch-model", "thinking":"high", "tools":"read,edit",
            "workspace":{"kind":"isolated","base":"@-"}, "env":{"DEMI_FAKE_SCRIPT":script}});
        let mut refused = spec.clone();
        refused["noQueue"] = json!(true);
        assert!(
            c.call("agents.spawn", refused).unwrap_err()["message"]
                .as_str()
                .unwrap()
                .contains("no_queue")
        );
        let limited = c.ok("agents.spawn", spec)["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let tail = c.spawn(&repo, &busy());
        assert_eq!(c.row(&limited)["lifecycle"]["state"], "queued");
        assert!(!w.agent_dir(&limited).exists());
        assert!(c.row(&limited)["workspaceId"].is_null());
        c.ok("agents.stop", json!({"id":blocker,"mode":"park"}));
        c.until(&limited, "rate-limited stop", |r| {
            r["lifecycle"]["state"] == "stopped" && r["lifecycle"]["reason"] == "rate_limited"
        });
        c.working(&tail); // Rate-limit exit releases its capacity, not an auto-resume.
        assert_eq!(c.row(&limited)["lifecycle"]["state"], "stopped");
        let original = c.transcript(&limited);
        let user = original["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["update"]["sessionUpdate"] == "user_message_chunk")
            .unwrap();
        assert_eq!(user["update"]["_meta"]["demi"]["origin"], "human");
        fs::write(&script, "{\"reply\":\"continued\"}\n").unwrap();
        // The row reads `stopped` from the rate limit on, while Pi is still
        // exiting; until it has, resume and send refuse as "stopping".
        let after_stop = |client: &mut Client, method: &str, params: Value| {
            let mut last = Value::Null;
            let ok = wait(|| match client.call(method, params.clone()) {
                Ok(v) => {
                    last = v;
                    true
                }
                Err(e) => {
                    assert_eq!(e["message"], "the agent is stopping", "{method}");
                    false
                }
            });
            assert!(ok, "{method} kept refusing");
            last
        };
        if action == "resume" {
            after_stop(&mut c, "agents.resume", json!({"id":limited}));
        } else {
            // The director reaches any agent; a worker only its parent and
            // descendants.
            let director = c.ok("director.ensure", json!({}))["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let mut caller = w.agent_client(&director);
            assert_eq!(
                after_stop(
                    &mut caller,
                    "agents.send",
                    json!({"id":limited,"text":"continue after limit","origin":"human"})
                ),
                "queued"
            );
        }
        assert_eq!(c.row(&limited)["lifecycle"]["state"], "queued");
        assert!(!w.agent_dir(&limited).join("launch.2.json").exists());
        w.kill_daemon();
        w.start();
        let mut c = w.client();
        assert_eq!(c.row(&limited)["lifecycle"]["state"], "queued");
        c.ok("agents.stop", json!({"id":tail,"mode":"park"}));
        c.idle(&limited);
        let transcript = c.transcript(&limited);
        let users = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["update"]["sessionUpdate"] == "user_message_chunk")
            .collect::<Vec<_>>();
        assert_eq!(users.len(), 2, "original task is not replayed");
        let continued = &users[1]["update"];
        assert!(
            continued["content"]["text"]
                .as_str()
                .unwrap()
                .contains("Re-check the current state")
        );
        assert_eq!(
            continued["_meta"]["demi"]["origin"],
            if action == "resume" {
                "demi"
            } else {
                "director"
            }
        );
        if action == "send" {
            assert!(
                continued["content"]["text"]
                    .as_str()
                    .unwrap()
                    .ends_with("continue after limit\n</agent-message>")
            );
        }
        for n in [1, 2] {
            let manifest: Value = serde_json::from_slice(
                &fs::read(w.agent_dir(&limited).join(format!("launch.{n}.json"))).unwrap(),
            )
            .unwrap();
            let argv = manifest["argv"].as_array().unwrap();
            for (flag, expected) in [
                ("--model", "provider/dispatch-model"),
                ("--thinking", "high"),
                (
                    "--tools",
                    "read,edit,dispatch,send,agents,stop,remove,wait,result,inbox,answer",
                ),
            ] {
                assert!(
                    argv.windows(2).any(|p| p[0] == flag && p[1] == expected),
                    "{manifest}"
                );
            }
        }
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
                    client.ok("director.ensure", json!({}))["id"]
                        .as_str()
                        .unwrap()
                        .to_owned()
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
    assert_eq!(row["cwd"], director_dir.to_string_lossy().as_ref());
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
        .call("agents.stop", json!({"id":id, "mode":"park"}))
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
    let refused = client.call(
        "agents.spawn",
        json!({"role":"director", "cwd":world.path("work")}),
    );
    assert!(
        refused.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("global director is managed"),
        "clients cannot create another root director"
    );
}

#[test]
fn a_busy_director_is_not_replaced_or_duplicated() {
    let mut world = World::new();
    world.start();
    let mut client = world.client();
    let director = client.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    client.idle(&director);
    client.ok(
        "agents.send",
        json!({"id":director, "text":ask("select", json!({}))}),
    );
    // The request and the `waiting_input` status are separate events, so a
    // row read between them shows the question with the previous status.
    client.until(&director, "director question", |row| {
        row["openRequests"] == 1 && row["status"] == "waiting_input"
    });
    let refused = client.call("director.new", json!({})).unwrap_err();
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
    w.start();
    let mut c = w.client();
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
fn slash_commands_models_and_session_controls_use_fake_pi_rpcs() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "hello");
    c.idle(&id);

    let commands = c.ok("agents.commands", json!({"id": id}));
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|command| { command["name"] == "review:1" && command["source"] == "extension" })
    );
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|command| { command["name"] == "skill:review" && command["source"] == "skill" })
    );
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|command| { command["name"] == "panel" && command["action"] == "attach_only" })
    );
    c.ok("agents.send", json!({"id": id, "text":"/handled"}));
    c.idle(&id);
    c.ok("agents.send", json!({"id": id, "text":"/handled-run"}));
    assert!(wait(|| {
        c.messages(&id).contains(&(
            "agent_message_chunk".into(),
            "ok: independent extension work".into(),
        ))
    }));
    c.idle(&id);

    let models = c.ok("agents.models", json!({"id": id}));
    assert_eq!(models["models"].as_array().unwrap().len(), 2);
    assert_eq!(models["currentModel"], "fake/fake-1");
    assert_eq!(models["thinking"], "minimal");
    let configured = c.ok(
        "agents.configure",
        json!({"id": id, "model": "fake/fake-2", "thinking": "high"}),
    );
    assert_eq!(
        configured,
        json!({"model":"fake/fake-2", "thinking":"high"})
    );

    let stats = c.ok(
        "agents.control",
        json!({"id": id, "action": {"kind":"session_stats"}}),
    );
    assert_eq!(stats["kind"], "session_stats");
    assert!(stats["data"]["tokens"]["total"].as_u64().unwrap() > 0);
    let name = c.ok(
        "agents.control",
        json!({"id": id, "action": {"kind":"set_session_name", "data":{"name":"feature"}}}),
    );
    assert_eq!(name["kind"], "session_name");
    assert_eq!(name["data"]["name"], "feature");
    let exported = c.ok(
        "agents.control",
        json!({"id": id, "action": {"kind":"export_html", "data":{"output_path":"/tmp/session.html"}}}),
    );
    assert_eq!(
        exported,
        json!({"kind":"exported", "data":{"path":"/tmp/session.html"}})
    );
    let copied = c.ok(
        "agents.control",
        json!({"id": id, "action": {"kind":"copy_assistant_text"}}),
    );
    assert_eq!(copied["data"]["text"], "ok: independent extension work");
    let compacted = c.ok(
        "agents.compact",
        json!({"id": id, "instructions":"preserve the active plan"}),
    );
    assert_eq!(compacted["tokensBefore"], 10);
    assert_eq!(compacted["estimatedTokensAfter"], 2);

    let slow = c.spawn(
        &w.path("work"),
        &format!("fake:{}", json!({"reply":"slow","chunks":40,"delay_ms":20})),
    );
    c.until(&slow, "active run", |row| row["status"] == "thinking");
    assert!(c.call("agents.compact", json!({"id": slow})).is_err());
    let log = fs::read_to_string(w.agent_dir(&slow).join("events.1.log")).unwrap();
    assert!(
        !log.lines()
            .any(|line| line.contains("\t\"type\":\"compact\"")),
        "unsafe busy compaction was not sent to Pi: {log}"
    );
    c.idle(&slow);
}

#[test]
fn dynamic_attach_only_command_is_refused_before_a_model_prompt() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "hello");
    c.idle(&id);

    let error = c
        .call("agents.send", json!({"id": id, "text":"/panel"}))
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
    let id = c.spawn(&w.path("work"), "hello");
    c.idle(&id);

    // The first send has no cached catalog (daemon preflight); the second
    // runs against the catalog the first one fetched.
    for _ in 0..2 {
        for text in ["/session", "/name feature", "/export /tmp/x.html", "/copy"] {
            let error = c
                .call("agents.send", json!({"id": id, "text": text}))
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

#[test]
fn caller_identity_derives_tree_depth_and_message_origin() {
    let mut world = World::new();
    world.start();
    let mut human = world.client();
    let director = human.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    human.idle(&director);
    let director_row = human.row(&director);
    assert_eq!(director_row["parentId"], Value::Null);
    assert_eq!(director_row["depth"], 0, "a root director is depth zero");

    let root = human.ok(
        "agents.spawn",
        json!({
            "role": "worker", "cwd": world.path("work"),
            "task": fake(json!({"reply": "human task"})),
            "parentId": director, "origin": "director", "name": "human-root"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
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
    assert_eq!(
        prompt(&root, "fake:{\"reply\":\"human task\"}")["_meta"]["demi"]["origin"],
        "human"
    );

    human.ok(
        "agents.send",
        json!({"id": root, "text": "human send", "origin": "director"}),
    );
    assert!(wait(|| human
        .messages(&root)
        .iter()
        .any(|(_, text)| text == "ok: human send")));
    assert_eq!(
        prompt(&root, "human send")["_meta"]["demi"]["origin"],
        "human"
    );

    let mut from_director = world.agent_client(&director);
    from_director.ok(
        "agents.send",
        json!({"id": root, "text": "director send", "origin": "human"}),
    );
    let director_send = agent_msg(
        director_row["name"].as_str().unwrap(),
        &director,
        "director send",
    );
    assert!(wait(|| human
        .messages(&root)
        .iter()
        .any(|(_, text)| *text == format!("ok: {director_send}"))));
    assert_eq!(
        prompt(&root, &director_send)["_meta"]["demi"]["origin"],
        "director"
    );
    let child = from_director.ok(
        "agents.spawn",
        json!({
            "role": "worker", "cwd": world.path("work"),
            "task": fake(json!({"reply": "director task"})),
            "parentId": root, "origin": "human", "name": "director-child"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child_row = human.idle(&child);
    assert_eq!(child_row["parentId"], director);
    assert_eq!(child_row["depth"], 1);
    assert_eq!(
        prompt(&child, "fake:{\"reply\":\"director task\"}")["_meta"]["demi"]["origin"],
        "director"
    );

    let mut from_child = world.agent_client(&child);
    let grandchild = from_child.ok(
        "agents.spawn",
        json!({
            "role": "worker", "cwd": world.path("work"),
            "task": fake(json!({"reply": "worker task"})),
            "parentId": director, "origin": "human", "name": "worker-grandchild"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let grandchild_row = human.idle(&grandchild);
    assert_eq!(grandchild_row["parentId"], child);
    assert_eq!(grandchild_row["depth"], 2);
    assert_eq!(
        prompt(&grandchild, "fake:{\"reply\":\"worker task\"}")["_meta"]["demi"]["origin"],
        "agent"
    );
    from_child.ok(
        "agents.send",
        json!({"id": grandchild, "text": "worker send", "origin": "director"}),
    );
    let worker_send = agent_msg("director-child", &child, "worker send");
    assert!(wait(|| human
        .messages(&grandchild)
        .iter()
        .any(|(_, text)| *text == format!("ok: {worker_send}"))));
    assert_eq!(
        prompt(&grandchild, &worker_send)["_meta"]["demi"]["origin"],
        "agent"
    );

    // No default depth limit (owner); `[limits] max_depth`
    // refusals are covered by configured_max_depth_is_enforced_….
    let mut from_grandchild = world.agent_client(&grandchild);
    let third = from_grandchild.ok(
        "agents.spawn",
        json!({"role": "worker", "cwd": world.path("work"),
               "task": fake(json!({"reply": "third level"})), "name": "third-level"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let third_row = human.idle(&third);
    assert_eq!(third_row["parentId"], grandchild);
    assert_eq!(third_row["depth"], 3);
    // Its result goes to the grandchild; let that turn settle first.
    assert!(wait(|| human.messages(&grandchild).iter().any(
        |(kind, text)| kind == "agent_message_chunk" && text.contains("third level")
    )));
    human.idle(&grandchild);
    let tree = human.ok("agents.list", json!({}));
    assert_eq!(tree.as_array().unwrap().len(), 5);
    let before = human.transcript(&grandchild)["entries"].clone();
    world.kill_daemon();
    world.start();
    let mut human = world.client();
    assert_eq!(
        human.transcript(&grandchild)["entries"],
        before,
        "restart reconstructs origin without resending"
    );
    human.ok("agents.stop", json!({"id":grandchild,"mode":"park"}));
    assert_eq!(
        human.transcript(&grandchild)["entries"],
        before,
        "finished-launch disk paging preserves origin"
    );
}

#[test]
fn queued_pi_messages_keep_caller_origins_across_daemon_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let worker = c.spawn(&w.path("work"), "worker caller");
    c.idle(&worker);
    // A worker may message only its parent and descendants: the target is
    // its child.
    let mut from_worker = w.agent_client(&worker);
    let target = from_worker.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":slow("a b c d e f g h", 8, 250)}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.until(&target, "busy target", |r| r["status"] == "thinking");
    let worker_name = c.row(&worker)["name"].as_str().unwrap().to_owned();
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    let worker_text = agent_msg(&worker_name, &worker, "queued worker follow-up");
    let director_text = agent_msg(&director_name, &director, "queued director steer");
    from_worker.ok(
        "agents.send",
        json!({"id":target,"text":"queued worker follow-up","mode":"follow_up","origin":"human"}),
    );
    let mut from_director = w.agent_client(&director);
    from_director.ok(
        "agents.send",
        json!({"id":target,"text":"queued director steer","mode":"steer","origin":"human"}),
    );
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert!(wait(|| {
        let messages = c.messages(&target);
        messages
            .iter()
            .any(|(_, text)| *text == format!("ok: {worker_text}"))
            && messages
                .iter()
                .any(|(_, text)| *text == format!("ok: {director_text}"))
    }));
    c.idle(&target);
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
    // The worker dispatched the target, so its task is the worker's.
    assert_eq!(users[0]["_meta"]["demi"]["origin"], "agent");
    assert_eq!(users[1]["content"]["text"], director_text.as_str());
    assert_eq!(users[1]["_meta"]["demi"]["origin"], "director");
    assert_eq!(users[2]["content"]["text"], worker_text.as_str());
    assert_eq!(users[2]["_meta"]["demi"]["origin"], "agent");
    c.ok("agents.stop", json!({"id":target,"mode":"park"}));
    assert_eq!(
        c.transcript(&target)["entries"],
        transcript["entries"],
        "disk replay agrees"
    );
}

#[test]
fn agent_remove_is_limited_to_the_director_or_the_callers_subtree() {
    let mut w = World::new();
    w.start();
    let mut human = w.client();
    let director = spawn_director(&mut human, &w, "director");
    let parent = human.spawn(&w.path("work"), &fake(json!({"reply": "parent"})));
    let sibling = human.spawn(&w.path("work"), &fake(json!({"reply": "sibling"})));
    let mut from_parent = w.agent_client(&parent);
    let child = from_parent.spawn(&w.path("work"), &fake(json!({"reply": "child"})));
    for id in [&parent, &sibling, &child] {
        human.idle(id);
        human.ok("agents.stop", json!({"id": id, "mode": "kill"}));
        human.until(id, "stopped", |r| r["lifecycle"]["state"] == "stopped");
    }

    let error = from_parent
        .call("agents.remove", json!({"id": sibling}))
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("not in your subtree"),
        "{error}"
    );
    let error = from_parent
        .call("agents.remove", json!({"id": director}))
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("not in your subtree"),
        "{error}"
    );
    from_parent.ok("agents.remove", json!({"id": child, "workspace": "keep"}));
    let mut from_director = w.agent_client(&director);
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
    fs::create_dir_all(world.path("home/config/demi")).unwrap();
    fs::write(
        world.path("home/config/demi/config.toml"),
        "[limits]\nmax_depth = 1\n",
    )
    .unwrap();
    world.start();
    let mut human = world.client();
    let root = human.ok(
        "agents.spawn",
        json!({"role": "worker", "cwd": world.path("work"), "name": "root"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(human.row(&root)["depth"], 1);
    let mut worker = world.agent_client(&root);
    let error = worker
        .call(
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

#[test]
fn daemon_kill_mid_turn_replays_without_duplicates() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(
        &w.path("work"),
        &slow("one two three four five six", 6, 300),
    );
    c.until(&id, "thinking", |r| r["status"] == "thinking");
    assert!(wait(|| !c
        .messages(&id)
        .iter()
        .all(|(k, _)| k != "agent_message_chunk")));
    let before = c.transcript(&id)["cursor"].clone();

    w.kill_daemon();
    // The shim keeps the agent alive and logging while demid is down.
    std::thread::sleep(Duration::from_millis(400));
    w.start();
    let mut c = w.client();
    let row = c.idle(&id);
    assert_eq!(row["lifecycle"]["state"], "running");
    let replies: Vec<_> = c
        .messages(&id)
        .into_iter()
        .filter(|(k, _)| k == "agent_message_chunk")
        .collect();
    assert_eq!(
        replies,
        [(
            "agent_message_chunk".into(),
            "one two three four five six".into()
        )],
        "one merged reply, nothing doubled"
    );
    // A subscriber that saw events up to `before` gets only later ones.
    let mut sub = w.client();
    sub.ok("events.subscribe", json!({"since": {id.clone(): before}}));
    let n = sub.note().unwrap();
    let c0 = &n["params"]["cursor"];
    let b = &before;
    let key = |c: &Value| (c["launch"].as_u64(), c["seq"].as_u64(), c["idx"].as_u64());
    assert!(key(c0) > key(b), "{c0} > {b}");
}

#[test]
fn requests_survive_restart_and_answers_stay_answered() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let reqs = c.ok("requests.list", json!({}));
    assert_eq!(reqs.as_array().unwrap().len(), 1, "{reqs}");
    let req_id = reqs[0]["id"].clone();

    w.kill_daemon();
    w.start();
    let mut c = w.client();
    let reqs = c.ok("requests.list", json!({"agentId": id}));
    assert_eq!(reqs[0]["id"], req_id, "the request survives the restart");
    assert_eq!(c.row(&id)["openRequests"], 1);

    let answer = json!({"kind": "elicitation", "response": {"action": "accept", "content": {"answer": "blue"}}});
    c.ok(
        "requests.respond",
        json!({"requestId": req_id, "response": answer}),
    );
    let again = c.call(
        "requests.respond",
        json!({"requestId": req_id, "response": answer}),
    );
    assert!(again.is_err(), "a second answer is refused: {again:?}");
    c.idle(&id);
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "thanks".into()))
    );

    // Restart again: the answer is in the log, so nothing reopens.
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    c.idle(&id);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(c.row(&id)["openRequests"], 0);
}

#[test]
fn pending_parent_request_route_survives_daemon_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = spawn_director(&mut c, &w, "director");
    c.idle(&parent);
    c.ok("agents.stop", json!({"id":parent,"mode":"kill"}));
    c.until(&parent, "stopped director", |r| {
        r["lifecycle"]["state"] == "stopped"
    });

    // A stopped parent cannot accept the route yet, leaving it persisted as
    // pending while the child asks its question.
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });
    assert!(request_pushes(&mut c, &parent).is_empty());
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );

    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "stopped");

    c.ok("agents.resume", json!({"id":parent}));
    c.idle(&parent);
    assert!(
        wait(|| request_pushes(&mut c, &parent).len() == 1),
        "the persisted pending route is delivered when the parent returns"
    );
}

#[test]
fn child_question_is_pushed_to_its_fake_director_and_answer_closes_owner_inbox() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = spawn_director(&mut c, &w, "director");
    c.idle(&parent);
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });

    let request = loop {
        let requests = c.ok("requests.list", json!({}));
        if let Some(request) = requests.as_array().unwrap().first() {
            break request.clone();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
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

    // A daemon restart replays the child's open request but must not re-push
    // a route already accepted by the fake director.
    w.kill_daemon();
    w.start();
    c = w.client();
    c.idle(&parent);
    assert_eq!(request_pushes(&mut c, &parent).len(), 1);
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );

    let mut director = w.agent_client(&parent);
    let answer =
        json!({"kind":"elicitation", "response":{"action":"accept", "content":{"answer":"red"}}});
    director.ok(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    c.idle(&worker);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    let late = c.call(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    assert_eq!(late.unwrap_err()["message"], "already answered");
}

#[test]
fn owner_answer_wins_over_parent_answer() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let parent = spawn_director(&mut owner, &w, "director");
    owner.idle(&parent);
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    owner.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });
    let request_id = loop {
        let requests = owner.ok("requests.list", json!({}));
        if let Some(request) = requests.as_array().unwrap().first() {
            break request["id"].as_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(wait(|| request_pushes(&mut owner, &parent)
        .iter()
        .any(|text| text.contains(&request_id))));

    let answer =
        json!({"kind":"elicitation", "response":{"action":"accept", "content":{"answer":"blue"}}});
    owner.ok(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    let late = director.call(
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
    let parent = spawn_director(&mut c, &w, "director");
    c.idle(&parent);
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });
    let request_id = loop {
        let requests = c.ok("requests.list", json!({}));
        if let Some(request) = requests.as_array().unwrap().first() {
            break request["id"].as_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(wait(|| request_pushes(&mut c, &parent)
        .iter()
        .any(|text| text.contains(&request_id))));

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let owner_barrier = barrier.clone();
    let owner_id = request_id.clone();
    let mut owner_client = w.client();
    let owner_join = std::thread::spawn(move || {
        owner_barrier.wait();
        owner_client.call(
            "requests.respond",
            json!({"requestId":owner_id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"red"}}}}),
        )
    });
    let parent_barrier = barrier.clone();
    let parent_id = request_id.clone();
    let mut parent_client = w.agent_client(&parent);
    let parent_join = std::thread::spawn(move || {
        parent_barrier.wait();
        parent_client.call(
            "requests.respond",
            json!({"requestId":parent_id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"blue"}}}}),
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
    let director_a = spawn_director(&mut owner, &w, "director-a");
    // The global director is unique; an unrelated human-rooted worker forms
    // the other subtree without manufacturing a second director.
    let director_b = owner.spawn(&w.path("work"), "unrelated subtree parent");
    owner.idle(&director_a);
    owner.idle(&director_b);

    let mut a = w.agent_client(&director_a);
    let child = a.spawn(&w.path("work"), &ask("select", json!({})));
    owner.until(&child, "child question", |r| r["status"] == "waiting_input");
    let mut child_client = w.agent_client(&child);
    let grandchild = child_client.spawn(&w.path("work"), &ask("confirm", json!({})));
    owner.until(&grandchild, "grandchild question", |r| {
        r["status"] == "waiting_input"
    });
    let mut b = w.agent_client(&director_b);
    let unrelated = b.spawn(&w.path("work"), &ask("input", json!({})));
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
    let outside = a.call("requests.list", json!({"agentId":unrelated}));
    assert!(
        outside.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("outside the caller's subtree")
    );
    let outside_answer = a.call(
        "requests.respond",
        json!({"requestId":owner.ok("requests.list", json!({"agentId":unrelated}))[0]["id"],"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"no"}}}}),
    );
    assert!(
        outside_answer.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("outside the caller's subtree")
    );
    // The detail endpoint follows the same scope for request bodies; the
    // row (with its open-request count) remains visible.
    let detail = a.ok("agents.get", json!({"id":unrelated}));
    assert_eq!(detail["requests"], json!([]));
    assert_eq!(detail["row"]["openRequests"], 1);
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
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("confirm", json!({"timeout": 300})));
    c.idle(&id);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(c.row(&id)["openRequests"], 0);
}

#[test]
fn park_then_send_relaunches_on_the_same_session() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    assert!(wait(|| !w.runtime().join(format!("s/{id}.sock")).exists()));

    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "two"})),
        "relaunched"
    );
    // A send returns at Pi's receipt, before its turn starts; the row is
    // still idle until then. Wait for the reply, not an idle row.
    assert!(wait(|| {
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "ok: two".into()))
    }));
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
    assert!(session.exists(), "Pi was given its session file");
}

#[test]
fn daemon_passes_configured_rate_limit_patterns_to_pi() {
    let mut w = World::new();
    let config = w.path("home/config/demi/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[rate_limit]\npatterns = ['custom window']\n").unwrap();
    w.start();
    let mut c = w.client();

    let custom = spawn_script(
        &mut c,
        &w,
        "configured-limit",
        "custom limit error",
        json!({"error":"CUSTOM WINDOW reached"}),
    );
    c.until(&custom, "custom rate limit", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });

    let outside_config = spawn_script(
        &mut c,
        &w,
        "outside-configured-limit",
        "default pattern is overridden",
        json!({"error":"429 rate limit"}),
    );
    let row = c.until(&outside_config, "ordinary error", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
}

#[test]
fn scripted_pi_rate_limits_stop_but_aborted_retries_do_not() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();

    // Codex's rewritten usage-limit text has no auto_retry events in Pi 1.4.
    let codex = spawn_script(
        &mut c,
        &w,
        "codex-limit",
        "codex request",
        json!({"error":"You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min."}),
    );
    let row = c.until(&codex, "rate limited", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });
    assert!(row["lifecycle"]["resetsAt"].is_null());
    assert!(wait(|| !w
        .runtime()
        .join(format!("s/{codex}.sock"))
        .exists()));

    // An exhausted retry exposes the same failure through auto_retry_end and
    // the assistant message, but Demi records one notice and parks the child.
    let exhausted = spawn_script(
        &mut c,
        &w,
        "exhausted-limit",
        "retry request",
        json!({"retry":{"initial_error":"429 rate limit", "final_error":"429 TOO MANY REQUESTS"}}),
    );
    c.until(&exhausted, "rate limited", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });
    assert!(wait(|| !w
        .runtime()
        .join(format!("s/{exhausted}.sock"))
        .exists()));
    let notices = c.transcript(&exhausted)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["update"]["sessionUpdate"] == "notice")
        .count();
    assert_eq!(notices, 1, "an exhausted retry has one notice");

    let normal = spawn_script(
        &mut c,
        &w,
        "ordinary-error",
        "ordinary failure",
        json!({"error":"provider exploded"}),
    );
    let row = c.until(&normal, "settled", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
    let notices = c.transcript(&normal)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["update"]["sessionUpdate"] == "notice")
        .count();
    assert_eq!(notices, 1, "a normal failure remains a single error notice");

    let backoff = spawn_script(
        &mut c,
        &w,
        "backoff-abort",
        "abort while waiting to retry",
        json!({"retry":{"initial_error":"429 rate limit", "final_error":"429 rate limit", "backoff_ms":5000}}),
    );
    c.until(&backoff, "retrying", |row| row["status"] == "retrying");
    c.ok("agents.interrupt", json!({"id":backoff}));
    let row = c.until(&backoff, "interrupted retry settled", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");

    let streaming = spawn_script(
        &mut c,
        &w,
        "stream-abort",
        "abort streamed retry",
        json!({"retry":{"initial_error":"429 rate limit", "final_error":"429 rate limit", "stream_delay_ms":5000}}),
    );
    assert!(
        wait(|| {
            c.messages(&streaming)
                .iter()
                .any(|(_, text)| text == "retrying")
        }),
        "the retry entered its streamed response"
    );
    c.ok("agents.interrupt", json!({"id":streaming}));
    let row = c.until(&streaming, "streaming retry abort settled", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
    for id in [backoff, streaming] {
        let transcript = c.transcript(&id);
        let errors = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["update"]["sessionUpdate"] == "notice")
            .count();
        assert_eq!(
            errors, 0,
            "an aborted retry isn't an error or rate limit: {id}"
        );
    }
}

#[test]
fn an_interrupted_turn_resumes_only_on_request_with_the_resume_message() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &slow("a b c d e f g h", 8, 500));
    c.until(&id, "thinking", |r| r["status"] == "thinking");

    // demid and the shim both die; the harness sees stdin EOF and exits.
    w.kill_daemon();
    let mut shim = Client::connect(&w.runtime().join(format!("s/{id}.sock")));
    shim.w.write_all(b"{\"op\":\"status\"}\n").unwrap();
    let st = loop {
        let v = shim.line().unwrap();
        if v.get("op").is_some() {
            break v;
        }
    };
    let (shim_pid, child) = (
        st["shimPid"].as_i64().unwrap(),
        st["childPid"].as_i64().unwrap(),
    );
    kill(Pid::from_raw(shim_pid as i32), Signal::SIGKILL).unwrap();
    assert!(wait(|| kill(Pid::from_raw(child as i32), None).is_err()));

    w.start();
    let mut c = w.client();
    let row = c.row(&id);
    assert_eq!(row["lifecycle"]["state"], "interrupted");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        c.row(&id)["lifecycle"]["state"],
        "interrupted",
        "never resumed by itself"
    );

    c.ok("agents.resume", json!({"id": id}));
    c.idle(&id);
    let msgs = c.messages(&id);
    let resume = msgs.iter().find(|(k, t)| {
        k == "agent_message_chunk" && t.starts_with("ok: Demi: your previous turn was interrupted")
    });
    assert!(resume.is_some(), "{msgs:?}");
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
    assert_eq!(c.call("agents.list", json!({})).unwrap_err()["code"], 2);
    assert_eq!(
        c.call("hello", json!({"client": "cli", "protocolVersion": 999}))
            .unwrap_err()["code"],
        2
    );
    // An M1 (protocol 3) client gets the version-mismatch error, whose
    // message the client prints with its "different version" hint.
    let m1 = c
        .call("hello", json!({"client": "cli", "protocolVersion": 3}))
        .unwrap_err();
    assert_eq!(m1["code"], 2);
    assert_eq!(
        m1["message"],
        format!("protocol 3 != daemon {PROTOCOL_VERSION}; run `demi daemon restart`")
    );
    assert_eq!(
        c.call(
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
        c.call("tui.presence", json!({"visible": true}))
            .unwrap_err()["code"],
        1,
        "non-TUI clients cannot report focus telemetry"
    );
    assert_eq!(c.call("nope", json!({})).unwrap_err()["code"], -32601);
    assert_eq!(
        c.ok("agents.wait", json!({"timeoutMs":0})),
        json!({"deliveries":[]})
    );
    assert_eq!(
        c.call("agents.result", json!({})).unwrap_err()["code"],
        -32602
    );
    assert_eq!(
        c.call("deliveries.ack", json!({"ids":[]})).unwrap_err()["code"],
        1
    );
    for method in [
        "agents.commands",
        "agents.compact",
        "agents.configure",
        "agents.models",
        "agents.control",
    ] {
        assert_eq!(c.call(method, json!({})).unwrap_err()["code"], -32602);
    }
    assert_eq!(
        c.call("mcp.catalog", json!({})).unwrap_err()["code"],
        -32602
    );
    assert_eq!(
        c.call(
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

impl Client {
    /// Every event a fresh subscriber gets from the ring, until it goes
    /// quiet: `(cursor, event)` pairs.
    fn history(sock: &Path, id: &str) -> Vec<(Value, Value)> {
        let mut c = Client::connect(sock);
        c.ok(
            "hello",
            json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
        );
        let zero = json!({"launch": 0, "seq": 0, "idx": 0});
        c.ok(
            "events.subscribe",
            json!({"ids": [id], "since": {id: zero}}),
        );
        c.r.get_ref()
            .set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        let mut out = Vec::new();
        while let Some(n) = c.note() {
            if n["method"] == "event" {
                out.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
            }
        }
        out
    }
}

/// Review finding 1/2: a dialog that timed out and one that was answered
/// replay to exactly the live events, cursors included, however long after
/// the deadlines demid restarts.
#[test]
fn replay_after_deadlines_reproduces_the_live_events() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let timed = json!({"method": "confirm", "title": "Quick?", "timeout": 300});
    let picked = json!({"method": "select", "title": "Pick", "options": ["red", "blue"]});
    let task = fake(json!({"tools": [
        {"name": "ask_user_question", "args": {}, "result": "a", "ask": timed},
        {"name": "ask_user_question", "args": {}, "result": "b", "ask": picked}],
        "reply": "done"}));
    let id = c.spawn(&w.path("work"), &task);
    let req = loop {
        let reqs = c.ok("requests.list", json!({}));
        if let Some(r) = reqs
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["body"]["request"]["message"] == "Pick")
        {
            break r["id"].clone();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let answer = json!({"kind": "elicitation", "response": {"action": "accept", "content": {"answer": "red"}}});
    c.ok(
        "requests.respond",
        json!({"requestId": req, "response": answer}),
    );
    c.idle(&id);
    let sock = w.runtime().join("demid.sock");
    let live = Client::history(&sock, &id);
    let closes: Vec<&Value> = live
        .iter()
        .filter(|(_, e)| e["type"] == "interaction_close")
        .map(|(_, e)| &e["data"]["outcome"])
        .collect();
    assert_eq!(closes, [&json!("expired"), &json!("answered")], "{live:?}");

    for _ in 0..2 {
        w.kill_daemon();
        std::thread::sleep(Duration::from_millis(350));
        w.start();
        w.client().idle(&id);
        assert_eq!(Client::history(&sock, &id), live, "replay == live");
    }
}

/// Review finding 3: a launch that fails doesn't block the next one.
#[test]
fn a_failed_relaunch_does_not_block_the_next() {
    let mut w = World::new();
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
        c.call("agents.send", json!({"id": id, "text": "two"}))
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
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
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
        n["method"] == "event" && n["params"]["event"]["data"]["content"]["text"] == "ok: three"
    });
    assert!(key(&n["params"]["cursor"]) > last);
}

#[test]
fn synthetic_exit_closes_replay_with_the_live_cursors_even_after_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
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
    w.kill_daemon();
    w.start();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

/// A single live launch really overflows the 10k ring, then resumes from
/// its start through disk replay (not a truncated in-memory suffix).
#[test]
fn subscribe_replays_a_live_launch_after_the_ring_really_overflows() {
    let mut w = World::new();
    w.start();
    let script = w.path("turn.jsonl");
    let tools = vec![json!({"name":"bash", "args":{"command":"true"}, "result":"ok"}); 1800];
    fs::write(
        &script,
        format!("{}\n", json!({"tools":tools,"reply":"done"})),
    )
    .unwrap();
    let mut c = w.client();
    let spawned = c.ok(
        "agents.spawn",
        json!({"role":"worker", "cwd":w.path("work"),
        "task":"large scripted turn", "env":{"DEMI_FAKE_SCRIPT":script}}),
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
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    c.ok(
        "agents.send",
        json!({"id": id, "text": &ask("select", json!({}))}),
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

/// The pid of the agent's fake Pi (its argv names the agent's session),
/// not its shim's (whose argv ends with the same command).
fn harness_pid(id: &str) -> i32 {
    let out = Command::new("pgrep")
        .args(["-f", &format!("^[^ ]+ fake-pi --mode rpc --session .*{id}")])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .next()
        .expect("fake pi running")
        .parse()
        .unwrap()
}

#[test]
fn a_harness_killed_mid_turn_is_interrupted_with_its_reason_and_send_resumes_it() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &slow("a b c d e f g h", 8, 500));
    c.until(&id, "thinking", |r| r["status"] == "thinking");
    let mut stderr = fs::OpenOptions::new()
        .append(true)
        .open(w.agent_dir(&id).join("stderr.1.log"))
        .unwrap();
    for n in 0..30 {
        writeln!(stderr, "trace line {n}").unwrap();
    }
    writeln!(stderr, "FATAL: out of memory").unwrap();
    kill(Pid::from_raw(harness_pid(&id)), Signal::SIGKILL).unwrap();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    let reason = row["lifecycle"]["reason"].as_str().unwrap();
    assert!(reason.starts_with("killed by SIGKILL\n"), "{reason}");
    assert!(reason.ends_with("FATAL: out of memory"), "{reason}");
    assert_eq!(reason.lines().count(), 21, "headline and a 20-line tail");

    // A send to an agent cut off mid-turn carries the resume context.
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "carry on"})),
        "relaunched"
    );
    // Prompt acceptance can precede agent_start and the streamed reply; a
    // freshly relaunched process can still report its initial idle status.
    // Observe this send's reply before checking that its turn has settled.
    let prefix = concat!(
        "ok: Demi: your previous turn was interrupted (",
        "its process ended: killed by SIGKILL",
    );
    let resumed = wait(|| {
        c.messages(&id).iter().any(|(kind, text)| {
            kind == "agent_message_chunk" && text.starts_with(prefix) && text.ends_with("carry on")
        })
    });
    assert!(resumed, "{:?}", c.messages(&id));
    c.idle(&id);

    // A crash at idle is interrupted too, but nothing was cut off: resume
    // sends no resume message.
    let pid = harness_pid(&id);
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
        c.messages(&id)
            .iter()
            .filter(|(_, t)| t.contains("Demi: your previous turn"))
            .count(),
        2,
        "an idle crash is resumed without a resume message: {:?}",
        c.messages(&id)
    );
}

/// Ticket 18's crash classification and ticket 16's synthetic closes must
/// agree live, from logs, and after restart (no actor for this dead launch).
#[test]
fn crash_reason_and_synthetic_closes_survive_push_replay_and_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let since = c.transcript(&id)["cursor"].clone();
    let sock = w.runtime().join("demid.sock");
    let (mut sub, mut live) = Client::replay(&sock, &id, since.clone());
    kill(Pid::from_raw(harness_pid(&id)), Signal::SIGKILL).unwrap();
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
    w.kill_daemon();
    w.start();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

#[test]
fn nonzero_exit_across_restart_resumes_with_context_but_clean_idle_exit_is_exited() {
    let mut w = World::new();
    let script = w.path("exiting-pi.py");
    fs::write(&script, r#"
import json, os, pathlib, sys, time
home = pathlib.Path(os.environ['HOME'])
ident = os.environ['DEMI_AGENT_ID']
finished = home/('finished-'+ident)
if finished.exists(): os.execv(sys.argv[1], [sys.argv[1], 'fake-pi']+sys.argv[2:])
code = int(os.environ.get('DEMI_TEST_EXIT', '0'))
for line in sys.stdin:
    r = json.loads(line)
    if r['type'] != 'prompt': continue
    for event in [dict(type='response', command='prompt', id=r['id'], success=True, data={'disposition':'started'}), dict(type='agent_start')]:
        print(json.dumps(event), flush=True)
    if code:
        while not (home/('exit-'+ident)).exists(): time.sleep(.01)
        print('FATAL: fake startup failed', file=sys.stderr, flush=True)
    else:
        print(json.dumps(dict(type='agent_settled', aborted=False)), flush=True)
    finished.touch()
    sys.exit(code)
"#).unwrap();
    let pi = json!(["python3", script, BIN]);
    w.start_with_pi(pi.clone());
    let mut c = w.client();
    let id = c.ok(
        "agents.spawn",
        json!({"task":"work", "role":"worker", "cwd":w.path("work"), "env":{"DEMI_TEST_EXIT":"7"}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.until(&id, "thinking", |r| r["status"] == "thinking");
    w.kill_daemon();
    fs::write(w.path(&format!("home/exit-{id}")), "").unwrap();
    assert!(wait(|| w.agent_dir(&id).join("exit.1.json").is_file()));
    w.start_with_pi(pi);
    let mut c = w.client();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    assert_eq!(
        row["lifecycle"]["reason"],
        "exit code 7\nFATAL: fake startup failed"
    );
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert!(
        c.messages(&id)
            .iter()
            .any(|(k, t)| k == "agent_message_chunk"
                && t.contains("previous turn was interrupted (its process ended: exit code 7")
                && t.contains("Re-check the current state"))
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
    let parent = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":"parent","name":"lead"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&parent);
    let mut from_parent = w.agent_client(&parent);
    let id = from_parent.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":slow("a b c d e f g h", 8, 500)}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.until(&id, "thinking", |r| r["status"] == "thinking");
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
    assert_eq!(
        c.ok("agents.interrupt", json!({"id": id})),
        json!({"cleared": []})
    );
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
    w.kill_daemon();
    w.start();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

#[test]
fn oversized_records_end_the_turn_and_replay_bounded() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let big = 9 << 20;
    let id = c.spawn(
        &w.path("work"),
        &fake(json!({"reply": "done", "blob_bytes": big, "agent_end_bytes": big})),
    );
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

    // A restarted daemon replays the same log to the same transcript.
    let before = c.transcript(&id)["entries"].clone();
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    c.idle(&id);
    assert_eq!(c.transcript(&id)["entries"], before);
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
    w.start();
    let mut c = w.client();
    let director = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let worker = c.spawn(&w.path("work"), "no model chosen");
    for id in [&director, &worker] {
        let row = c.until(id, "reported model", |row| row["model"] == "fake/fake-1");
        assert_eq!(row["thinking"], "minimal", "{row}");
    }

    c.ok(
        "agents.configure",
        json!({"id": worker, "thinking": "high"}),
    );
    c.until(&worker, "reported thinking after configure", |row| {
        row["thinking"] == "high" && row["model"] == "fake/fake-1"
    });

    // A restarted demid learns it again from the still-running harness.
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    c.until(&director, "reported model after restart", |row| {
        row["model"] == "fake/fake-1" && row["thinking"] == "minimal"
    });
}

#[test]
fn rows_carry_extension_ui_and_the_queue_and_dequeue_keeps_the_turn_running() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let task = format!(
        "fake:{}",
        json!({"reply":"long answer","chunks":30,"delay_ms":100,"ui":[
            {"method":"setStatus","statusKey":"mcp","statusText":"2 servers"},
            {"method":"setWidget","widgetKey":"todo","widgetLines":["- a","- b"],"widgetPlacement":"belowEditor"}
        ]})
    );
    // A worker reaches its descendants: the peer that messages this agent
    // below is its parent.
    let peer = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":"peer","name":"peer"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&peer);
    let id = w.agent_client(&peer).ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":task}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let row = c.until(&id, "extension ui on the row", |row| {
        row["extensionStatus"]["mcp"] == "2 servers" && row["widgets"][0]["key"] == "todo"
    });
    assert_eq!(row["widgets"][0]["placement"], "below_editor", "{row}");
    assert_eq!(row["widgets"][0]["lines"], json!(["- a", "- b"]));

    c.ok(
        "agents.send",
        json!({"id": id, "text": "owner afterthought", "mode": "follow_up"}),
    );
    let row = c.until(&id, "queued follow-up", |row| {
        row["queued"][0]["text"] == "owner afterthought"
    });
    assert_eq!(row["queued"][0]["followUp"], true, "{row}");
    assert_eq!(row["queued"][0]["origin"], "human", "{row}");
    // Another agent's message in the same queue is not the owner's to edit.
    w.agent_client(&peer).ok(
        "agents.send",
        json!({"id": id, "text": "peer note", "mode": "follow_up"}),
    );
    // A row carries each queued message's first line; an agent's message
    // previews as its sender and body, not the envelope's opening tag.
    let peer_tag = "from peer: peer note";
    c.until(&id, "peer note queued", |row| {
        row["queued"][1]["text"] == peer_tag && row["queued"][1]["origin"] == "agent"
    });

    let cleared = c.ok("agents.dequeue", json!({"id": id}));
    assert_eq!(cleared["cleared"], json!(["owner afterthought"]));
    let row = c.until(&id, "only the peer note requeued", |row| {
        row["queued"].as_array().is_some_and(|q| q.len() == 1)
    });
    assert_eq!(row["queued"][0]["text"], peer_tag, "{row}");
    assert_eq!(row["queued"][0]["origin"], "agent", "{row}");
    assert_eq!(row["queued"][0]["followUp"], true, "{row}");
    c.until(&id, "queue emptied", |row| row.get("queued").is_none());
    let row = c.idle(&id);
    assert_eq!(
        row["lifecycle"]["state"], "running",
        "dequeue never interrupts"
    );
    let messages = c.messages(&id);
    assert!(
        messages
            .iter()
            .any(|(_, text)| text.contains("long answer")),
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

    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    let row = c.until(&id, "parked", |row| row["lifecycle"]["state"] == "parked");
    assert!(row.get("extensionStatus").is_none(), "{row}");
    assert!(row.get("widgets").is_none(), "{row}");
}

#[test]
fn agent_sends_are_attributed_and_reach_only_parent_and_subtree() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = spawn_director(&mut c, &w, "director");
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    let mut from_director = w.agent_client(&director);
    let spawn = |client: &mut Client, name: &str| {
        client.ok(
            "agents.spawn",
            json!({"role":"worker","cwd":w.path("work"),"task":"hello","name":name}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let worker = spawn(&mut from_director, "impl");
    let sibling = spawn(&mut from_director, "sibling");
    let mut from_worker = w.agent_client(&worker);
    let child = spawn(&mut from_worker, "impl-child");
    for id in [&worker, &sibling, &child] {
        c.idle(id);
    }
    c.idle(&director);
    let refusal = |client: &mut Client, method: &str, params: Value| -> String {
        client.call(method, params).unwrap_err()["message"]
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
        "ok: hello"
    );
    assert_eq!(c.row(&sibling)["lifecycle"]["state"], "running");

    // A worker messages its parent and its child; the recipient sees who sent it.
    from_worker.ok(
        "agents.send",
        json!({"id": director, "text": "Architecture note: use one renderer."}),
    );
    let to_director = agent_msg("impl", &worker, "Architecture note: use one renderer.");
    assert!(
        wait(|| c
            .messages(&director)
            .iter()
            .any(|(kind, text)| kind == "user_message_chunk" && *text == to_director)),
        "{:?}",
        c.messages(&director)
    );
    from_worker.ok("agents.send", json!({"id": child, "text": "next step"}));
    let to_child = agent_msg("impl", &worker, "next step");
    assert!(wait(|| c
        .messages(&child)
        .iter()
        .any(|(_, text)| *text == format!("ok: {to_child}"))));
    from_worker.ok("agents.wait", json!({"ids": [child], "timeoutMs": 0}));

    // The director reaches any other agent; the owner's sends stay plain.
    from_director.ok("agents.send", json!({"id": child, "text": "from above"}));
    let from_above = agent_msg(&director_name, &director, "from above");
    assert!(wait(|| c
        .messages(&child)
        .iter()
        .any(|(_, text)| *text == format!("ok: {from_above}"))));
    c.ok("agents.send", json!({"id": child, "text": "owner words"}));
    assert!(wait(|| c
        .messages(&child)
        .iter()
        .any(|(_, text)| text == "ok: owner words")));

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
fn wait_returns_early_when_the_owner_steers_the_waiting_agent() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = spawn_director(&mut c, &w, "director");
    // The director is mid-turn (as in a tool call); its wait covers its
    // descendants, of which none settles.
    c.ok(
        "agents.send",
        json!({"id": director, "text": slow("a b c d e f g h i j", 40, 250)}),
    );
    c.until(&director, "busy director", |r| r["status"] == "thinking");
    let waiter = {
        let mut from_director = w.agent_client(&director);
        std::thread::spawn(move || {
            let started = Instant::now();
            let result = from_director.ok("agents.wait", json!({"timeoutMs": 12000}));
            (result, started.elapsed())
        })
    };
    std::thread::sleep(Duration::from_millis(500));
    let sent = Instant::now();
    c.ok(
        "agents.send",
        json!({"id": director, "text": "owner: stop and look at this", "mode": "steer"}),
    );
    let (result, elapsed) = waiter.join().unwrap();
    assert_eq!(result, json!({"deliveries": [], "ownerMessage": true}));
    assert!(
        sent.elapsed() < Duration::from_secs(8) && elapsed < Duration::from_secs(10),
        "returned after {elapsed:?}"
    );
    // A message the owner queued as a follow-up does not end a wait: it
    // arrives only after the whole run, not after this tool call.
    c.idle(&director);
    c.ok(
        "agents.send",
        json!({"id": director, "text": slow("a b c d e f g h i j", 40, 250)}),
    );
    c.until(&director, "busy again", |r| r["status"] == "thinking");
    c.ok(
        "agents.send",
        json!({"id": director, "text": "owner: later", "mode": "follow_up"}),
    );
    c.until(&director, "follow-up queued", |r| {
        r["queued"][0]["origin"] == "human" && r["queued"][0]["followUp"] == true
    });
    let mut from_director = w.agent_client(&director);
    let started = Instant::now();
    let result = from_director.ok("agents.wait", json!({"timeoutMs": 1000}));
    assert_eq!(result, json!({"deliveries": []}));
    assert!(started.elapsed() >= Duration::from_millis(900));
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
    let launched = c.spawn(&w.path("work"), "launched task");
    c.idle(&launched);
    c.ok("agents.stop", json!({"id": launched, "mode": "park"}));
    c.until(&launched, "parked", |r| r["lifecycle"]["state"] == "parked");
    let holder = c.spawn(&w.path("work"), &busy());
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

    w.kill_daemon();
    w.start();
    let mut c = w.client();
    c.ok("agents.resume", json!({"id": q1}));
    assert_eq!(c.row(&q1)["lifecycle"]["state"], "queued");
    assert_eq!(
        c.ok("agents.send", json!({"id": launched, "text": "second"})),
        "queued"
    );
    c.ok("agents.stop", json!({"id": holder, "mode": "kill"}));
    c.idle(&q1);
    let q1_texts: Vec<String> = c
        .messages(&q1)
        .into_iter()
        .filter(|(kind, _)| kind == "user_message_chunk")
        .map(|(_, text)| text)
        .collect();
    assert_eq!(q1_texts, ["q1 task", "held for q1"], "{q1_texts:?}");
    c.idle(&launched);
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
    w.start();
    let mut c = w.client();
    let lead = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":"lead","name":"lead"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&lead);
    let mut from_lead = w.agent_client(&lead);
    let kid = from_lead.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":"kid","name":"kid"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&kid);

    let path = "/tmp/x does not build";
    from_lead.ok("agents.send", json!({"id": kid, "text": path}));
    let wrapped = agent_msg("lead", &lead, path);
    assert!(
        wait(|| c
            .messages(&kid)
            .iter()
            .any(|(kind, text)| kind == "user_message_chunk" && *text == wrapped)),
        "{:?}",
        c.messages(&kid)
    );
    c.idle(&kid);
    // A built-in name is never runnable through a send: wrapped too.
    let builtin = "/name the branch feat-x";
    from_lead.ok("agents.send", json!({"id": kid, "text": builtin}));
    let wrapped = agent_msg("lead", &lead, builtin);
    assert!(
        wait(|| c
            .messages(&kid)
            .iter()
            .any(|(kind, text)| kind == "user_message_chunk" && *text == wrapped)),
        "{:?}",
        c.messages(&kid)
    );
    c.idle(&kid);
    from_lead.ok("agents.send", json!({"id": kid, "text": "/handled-run"}));
    assert!(
        wait(|| c
            .messages(&kid)
            .iter()
            .any(|(_, text)| text == "ok: independent extension work")),
        "{:?}",
        c.messages(&kid)
    );
    c.idle(&kid);
    // Stopped, the recipient's last discovered list still names the
    // extension command: it relaunches and runs, unwrapped.
    c.ok("agents.stop", json!({"id": kid, "mode": "park"}));
    c.until(&kid, "parked", |r| r["lifecycle"]["state"] == "parked");
    let before = c
        .messages(&kid)
        .iter()
        .filter(|(_, text)| text == "ok: independent extension work")
        .count();
    from_lead.ok("agents.send", json!({"id": kid, "text": "/handled-run"}));
    assert!(
        wait(|| c
            .messages(&kid)
            .iter()
            .filter(|(_, text)| text == "ok: independent extension work")
            .count()
            > before),
        "{:?}",
        c.messages(&kid)
    );
    c.idle(&kid);
    let mut from_kid = w.agent_client(&kid);
    from_kid.ok(
        "agents.send",
        json!({"id": lead, "text": "/etc/y is missing"}),
    );
    let up = agent_msg("kid", &kid, "/etc/y is missing");
    assert!(wait(|| {
        c.messages(&lead)
            .iter()
            .any(|(kind, text)| kind == "user_message_chunk" && *text == up)
    }));

    for (method, params) in [
        ("agents.send", json!({"id": "01NOSUCHAGENT", "text": "hi"})),
        (
            "agents.stop",
            json!({"id": "01NOSUCHAGENT", "mode": "park"}),
        ),
        ("agents.interrupt", json!({"id": "01NOSUCHAGENT"})),
        (
            "agents.wait",
            json!({"ids": ["01NOSUCHAGENT"], "timeoutMs": 0}),
        ),
    ] {
        let error = from_kid.call(method, params).unwrap_err();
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
    let lead = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":"lead","name":"lead"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&lead);
    let kid = w.agent_client(&lead).ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":"kid","name":"kid"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&kid);
    c.ok("agents.stop", json!({"id": lead, "mode": "kill"}));
    c.ok("agents.stop", json!({"id": kid, "mode": "park"}));
    c.until(&lead, "stopped", |r| r["lifecycle"]["state"] == "stopped");
    c.until(&kid, "parked", |r| r["lifecycle"]["state"] == "parked");
    let error = c.call("agents.remove", json!({"id": lead})).unwrap_err();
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
    let holder = c.spawn(&w.path("work"), &busy());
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

    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert_eq!(
        c.ok("agents.send", json!({"id": q, "text": "new text"})),
        "queued"
    );
    assert!(c.row(&q)["held"].is_null(), "{}", c.row(&q));
    c.ok("agents.stop", json!({"id": holder, "mode": "kill"}));
    c.idle(&q);
    let texts: Vec<String> = c
        .messages(&q)
        .into_iter()
        .filter(|(kind, _)| kind == "user_message_chunk")
        .map(|(_, text)| text)
        .collect();
    assert_eq!(
        texts,
        ["the original task", "held note", "new text"],
        "{texts:?}"
    );
    // A free slot: the send relaunches at once, in the same order.
    assert_eq!(
        c.ok("agents.send", json!({"id": q2, "text": "now"})),
        "relaunched"
    );
    c.idle(&q2);
    let texts: Vec<String> = c
        .messages(&q2)
        .into_iter()
        .filter(|(kind, _)| kind == "user_message_chunk")
        .map(|(_, text)| text)
        .collect();
    assert_eq!(texts, ["second task", "held two", "now"], "{texts:?}");
}
