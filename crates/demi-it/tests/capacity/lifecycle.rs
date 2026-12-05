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
    c.idle(&worker);
    let director = ensure_director(&mut c);
    let beside = c.spawn(&w.path("work"), "admitted beside idle worker");
    c.idle(&beside);
    assert!(
        c.messages(&beside)
            .iter()
            .any(|(_, text)| text == "idle work did not use a slot")
    );

    // Observe after the old timer would have fired but before the new one
    // can fire. These waits exercise the timer itself, not peer readiness.
    std::thread::sleep(Duration::from_secs(15));
    w.restart();
    let mut c = w.client();
    for id in [&worker, &beside, &director] {
        assert_eq!(c.row(id)["lifecycle"]["state"], "interrupted");
        assert!(!w.agent_dir(id).join("launch.2.json").exists());
    }
    // Explicit relaunch starts the new idle baseline without replaying tasks.
    w.scripted(json!({"reusable":pi_telemetry(),"cases":[]}));
    w.ok(&["agent", "resume", "--all"]);
    for id in [&worker, &beside, &director] {
        c.idle(id);
    }
    std::thread::sleep(Duration::from_secs(50));
    assert_eq!(
        c.row(&worker)["lifecycle"]["state"],
        "running",
        "restart resets the idle timer"
    );
    let parked = c.until_for(
        &worker,
        "configured auto park",
        Duration::from_secs(25),
        |row| row["lifecycle"]["state"] == "parked",
    );
    assert_eq!(parked["lifecycle"]["auto"]["idleMinutes"], 1);
    assert_eq!(
        parked["lastActivity"]["summary"],
        "Auto-parked after 1m idle"
    );
    assert_eq!(c.row(&director)["lifecycle"]["state"], "running");
    assert_eq!(c.row(&director)["status"], "idle");

    w.expect_case("worker", vec![start_exchange("spend the one slot")]);
    w.expect_prompt("wake after auto park", "the queued wake reached Pi");
    let holder = c.spawn(&w.path("work"), "spend the one slot");
    c.working(&holder);
    assert_eq!(
        c.ok(
            "agents.send",
            json!({"id":worker,"text":"wake after auto park"})
        ),
        "queued"
    );
    c.ok("agents.stop", json!({"id":holder,"mode":"kill"}));
    c.idle(&worker);
    assert!(w.agent_dir(&worker).join("launch.3.json").is_file());
    let messages = c.messages(&worker);
    assert!(
        messages
            .iter()
            .any(|(_, text)| text == "the queued wake reached Pi")
    );
    assert_eq!(
        messages
            .iter()
            .filter(|(_, text)| text == "worker finishes and idles")
            .count(),
        1
    );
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
