//! Admission and idle lifecycle at the real daemon/CLI boundary.
use super::*;
use common::{pi_pid, pi_resume_text, pi_telemetry};

fn start_exchange(task: &str) -> Value {
    json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        {"record":{"type":"message_end","message":{"role":"user","content":task}}}
    ]})
}

#[test]
fn idle_auto_park_and_send_relaunches_workers_but_not_directors() {
    let mut w = World::new();
    w.config("[limits]\nmax_running = 1\nwriters_per_repo = 1\n[park]\nidle_minutes = 1\n");
    w.expect_prompt("worker finishes and idles", "the worker finished");
    w.expect_prompt(
        "admitted beside idle worker",
        "idle work did not use a slot",
    );
    w.start();
    let mut c = w.client();
    let worker = c.spawn(&w.path("work"), "worker finishes and idles");
    c.idle_after_reply(&worker, "the worker finished");
    let worker_name = c.row(&worker)["name"].as_str().unwrap().to_owned();
    let director = ensure_director(&mut c);
    let beside = c.spawn(&w.path("work"), "admitted beside idle worker");
    c.idle_after_reply(&beside, "idle work did not use a slot");
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "running");

    w.stop_daemon();
    // A real restart and a fresh writer generation, with only the duration
    // accelerated so the real tick, guard, proof, and queue stay in the test.
    w.start_daemon_with_entry("__daemon-auto-park-test", &[]);
    let mut c = w.client();
    for id in [&worker, &beside, &director] {
        assert_eq!(c.row(id)["lifecycle"]["state"], "interrupted");
        assert!(!w.agent_dir(id).join("launch.2.json").exists());
    }
    w.scripted(json!({"reusable":pi_telemetry(),"cases":[]}));
    w.ok(&["agent", "resume", "--all"]);
    for id in [&worker, &beside] {
        let parked = c.until(id, "auto-parked after generation 2", |row| {
            row["lifecycle"]["state"] == "parked"
        });
        assert_eq!(parked["lifecycle"]["auto"]["idleMinutes"], 1);
        assert_eq!(
            parked["lastActivity"]["summary"],
            "Auto-parked after 1m idle"
        );
        // The exit receipt is written after the daemon reaps the guard.
        // Require its generation-specific writer proof and peer exit too.
        w.assert_script_exit(id, 2);
        assert_eq!(
            fs::read_to_string(w.agent_dir(id).join("writer.headless-2.proof")).unwrap(),
            "headless-2 reaped\n"
        );
        common::wait_for_child_exit(pi_pid(&w, id, 2));
    }
    c.idle(&director);

    w.expect_case("worker", vec![start_exchange("spend the one slot")]);
    w.expect_prompt("wake after auto park", "the queued wake reached Pi");
    let holder = c.spawn(&w.path("work"), "spend the one slot");
    c.working(&holder);
    assert_eq!(
        w.ok(&["message", "send", &worker, "wake after auto park"]),
        format!("{worker_name}: queued\n")
    );
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "queued");
    let dir = w.agent_dir(&worker);
    assert!(
        !dir.join("launch.3.json").exists(),
        "the slot is still held"
    );
    w.ok(&["agent", "stop", "--kill", &holder]);
    // Check generation 3 after it can already have parked again, not in
    // the transient idle interval between the reply and the next tick.
    w.assert_script_exit(&worker, 3);
    assert_eq!(c.transcript(&worker)["cursor"]["launch"], 3);
    assert_eq!(
        c.messages(&worker),
        [
            (
                "user_message_chunk".into(),
                "worker finishes and idles".into()
            ),
            ("agent_message_chunk".into(), "the worker finished".into()),
            ("user_message_chunk".into(), "wake after auto park".into()),
            (
                "agent_message_chunk".into(),
                "the queued wake reached Pi".into()
            ),
        ]
    );
    let session = w
        .path("home/data/demi/pi-sessions")
        .join(&worker)
        .join(format!("{worker}.jsonl"));
    for launch in [1, 2, 3] {
        let manifest: Value =
            serde_json::from_slice(&fs::read(dir.join(format!("launch.{launch}.json"))).unwrap())
                .unwrap();
        assert!(
            manifest["argv"]
                .as_array()
                .unwrap()
                .windows(2)
                .any(|pair| { pair == ["--session", session.to_str().unwrap()] }),
            "generation {launch} did not reuse the session: {manifest}"
        );
    }
    assert!(!dir.join("launch.4.json").exists());
    assert_eq!(c.row(&director)["lifecycle"]["state"], "running");
}

#[test]
fn limits_resume_all_queues_excess_and_never_auto_resumes_interrupted() {
    let mut w = World::new();
    w.limits(4, 3);
    w.start();
    let mut c = w.client();
    let ids: Vec<_> = (0..4)
        .map(|i| {
            let task = format!("original work {i}");
            w.expect_case("worker", vec![start_exchange(&task)]);
            c.spawn_named(&w.path("work"), &task, &format!("w{i}"))
        })
        .collect();
    let mut continuations = Vec::new();
    for id in &ids {
        c.working(id);
        kill(Pid::from_raw(pi_pid(&w, id, 1)), Signal::SIGKILL).unwrap();
        let row = c.until(id, "interrupted", |r| {
            r["lifecycle"]["state"] == "interrupted"
        });
        let exit = w.agent_dir(id).join("exit.1.json");
        assert!(wait(|| exit.exists()));
        let reason = row["lifecycle"]["reason"]
            .as_str()
            .and_then(|r| r.lines().next())
            .map_or_else(
                || "its process ended".to_owned(),
                |reason| format!("its process ended: {reason}"),
            );
        let expected = pi_resume_text(&w, id, 1, &reason);
        if !continuations
            .iter()
            .any(|case: &Vec<Value>| case[0]["expect"]["message"] == expected)
        {
            continuations.push(vec![start_exchange(&expected)]);
        }
    }
    w.kill_daemon();
    w.limits(2, 3);
    w.scripted(json!({"reusable":pi_telemetry(),"cases":continuations}));
    w.start();
    let mut c = w.client();
    for id in &ids {
        assert_eq!(c.row(id)["lifecycle"]["state"], "interrupted");
        assert!(!w.agent_dir(id).join("launch.2.json").exists());
    }

    let output = w.ok(&["agent", "resume", "--all"]);
    assert_eq!(output.matches(": queued").count(), 2, "{output}");
    assert!(wait(|| {
        let rows = c.ok("agents.list", json!({}));
        let rows = rows.as_array().unwrap();
        let active = rows
            .iter()
            .filter(|row| row["lifecycle"]["state"] == "running" && row["status"] == "thinking")
            .count();
        let queued = rows
            .iter()
            .filter(|row| row["lifecycle"]["state"] == "queued")
            .count();
        active == 2 && queued == 2
    }));
}
