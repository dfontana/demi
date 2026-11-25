//! Opt-in ntfy phone push (DESIGN §12) end to end: a fake `curl` first on
//! PATH records every call, so nothing reaches the network or the real curl.
use super::desktop_cases::{answer, failed, question};
use super::*;
use common::pi_text_exchange;

fn send(c: &mut Client, id: &str, text: &str) {
    c.ok("agents.send", json!({"id":id,"text":text}));
}

fn director_text(w: &World, c: &mut Client, id: &str, input: &str, output: &str) {
    w.expect_case("director", vec![pi_text_exchange(input, output)]);
    send(c, id, input);
}

fn working(task: &str) -> Value {
    json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}}
    ]})
}

const NTFY: &str =
    "[notify.ntfy]\nserver_url = 'https://example.invalid/prefix/'\ntopic = 'test-topic'\n";

/// One recorded curl invocation.
struct Call {
    pid: i32,
    body: String,
    args: Vec<String>,
}

impl Call {
    fn title(&self) -> &str {
        self.args
            .iter()
            .find_map(|arg| arg.strip_prefix("Title: "))
            .unwrap()
    }
}

/// A World whose PATH starts with a fake `curl` that appends one line per
/// call (pid, stdin, argv), then exits 22 if `curl-fail` exists, hangs if
/// `curl-hang` exists, and otherwise answers HTTP 200.
fn ntfy_world() -> World {
    let mut w = World::new();
    let bin = w.path("fake-bin");
    fs::create_dir(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\nbody=$(cat)\nline=\"$$\t$body\"\nfor a; do line=\"$line\t$a\"; done\n\
         printf '%s\\n' \"$line\" >> '{log}'\n[ -e '{fail}' ] && exit 22\n\
         [ -e '{hang}' ] && exec sleep 60\nprintf 200\n",
        log = w.path("curl.log").display(),
        fail = w.path("curl-fail").display(),
        hang = w.path("curl-hang").display(),
    );
    fs::write(bin.join("curl"), script).unwrap();
    fs::set_permissions(bin.join("curl"), fs::Permissions::from_mode(0o755)).unwrap();
    // No real curl can be found if the test recorder is missing. Only
    // expose the host executables that these disposable worlds need.
    let path = std::env::var_os("PATH").unwrap_or_default();
    for command in ["cat", "sleep", "jj"] {
        let path = std::env::split_paths(&path)
            .map(|dir| dir.join(command))
            .find(|path| path.is_absolute() && path.is_file())
            .unwrap_or_else(|| panic!("test requires {command} on PATH"));
        std::os::unix::fs::symlink(path, bin.join(command)).unwrap();
    }
    w.extra_env.push(("PATH".into(), bin.display().to_string()));
    w
}

fn calls(w: &World) -> Vec<Call> {
    fs::read_to_string(w.path("curl.log"))
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let mut fields = line.split('\t');
            Call {
                pid: fields.next().unwrap().parse().unwrap(),
                body: fields.next().unwrap().to_owned(),
                args: fields.map(str::to_owned).collect(),
            }
        })
        .collect()
}

/// Wait for exactly `n` calls in all, never more, and return the titles.
fn titles(w: &World, n: usize) -> Vec<String> {
    let mut got = Vec::new();
    let ok = wait(|| {
        got = calls(w).iter().map(|c| c.title().to_owned()).collect();
        assert!(got.len() <= n, "unexpected push: {got:?}");
        got.len() == n
    });
    assert!(ok, "expected {n} pushes, got {got:?}");
    got
}

/// Long enough for the 2 s idle settle and a 2 s periodic recheck.
fn quiet(w: &World, n: usize) {
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(calls(w).len(), n, "{:?}", titles(w, calls(w).len()));
}

fn quiet_for(w: &World, n: usize, duration: Duration) {
    std::thread::sleep(duration);
    let got: Vec<_> = calls(w)
        .iter()
        .map(|call| call.title().to_owned())
        .collect();
    assert_eq!(got.len(), n, "unexpected ntfy calls: {got:?}");
}

#[test]
fn ntfy_pushes_director_attention_once_with_fixed_text_and_curl_arguments() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);

    // A worker's failure is not director attention.
    failed(&w, "worker", "worker failure", "boom", false);
    let worker = c.spawn_named(&w.path("work"), "worker failure", "failing");
    assert!(wait(
        || c.ok("agents.result", json!({"id":worker}))["status"] == "error"
    ));
    question(&w, "director", "first question", "first-color");
    send(&mut c, &d, "first question");
    assert_eq!(titles(&w, 1), ["Director needs input"]);
    answer(&mut c, &d);
    assert_eq!(titles(&w, 2)[1], "Director settled");

    // A failed retry and its settlement are one error; a later question is
    // still new attention, then the turn's successful finish.
    failed(&w, "director", "fail after retry", "network error", true);
    send(&mut c, &d, "fail after retry");
    assert_eq!(titles(&w, 3)[2], "Director error");
    c.idle(&d);
    question(&w, "director", "second question", "second-color");
    send(&mut c, &d, "second question");
    assert_eq!(titles(&w, 4)[3], "Director needs input");
    answer(&mut c, &d);
    assert_eq!(titles(&w, 5)[4], "Director settled");

    failed(
        &w,
        "director",
        "rate limit",
        "You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min.",
        false,
    );
    send(&mut c, &d, "rate limit");
    assert_eq!(titles(&w, 6)[5], "Director rate limited");

    for (call, (title, tag, text)) in calls(&w).iter().skip(1).zip([
        (
            "Director settled",
            "white_check_mark",
            "finished; no agents have work in progress.",
        ),
        (
            "Director error",
            "warning",
            "encountered an error. Check Demi.",
        ),
        (
            "Director needs input",
            "question",
            "waiting for your answer in Demi.",
        ),
    ]) {
        assert_eq!(call.body, format!("director: {text}"));
        let expected = [
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--globoff",
            "--proto",
            "=http,https",
            "--connect-timeout",
            "5",
            "--max-time",
            "10",
            "--request",
            "POST",
            "--header",
            "Content-Type: text/plain; charset=utf-8",
            "--header",
            &format!("Title: {title}"),
            "--header",
            &format!("Tags: {tag}"),
            "--header",
            "Priority: 3",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
            "--data-binary",
            "@-",
            "--url",
            "https://example.invalid/prefix/test-topic",
        ];
        assert_eq!(call.args, expected);
    }
    assert_eq!(
        calls(&w)[5].body,
        "director: stopped after a rate limit. Check Demi."
    );
}

#[test]
fn ntfy_idle_is_scoped_to_the_director_tree_and_ignores_unrelated_worker_attention() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);
    // This human-parented worker is outside the director's tree. Its open
    // question neither becomes phone attention nor delays the director's idle.
    question(&w, "worker", "unrelated question", "unrelated-color");
    let worker = c.spawn(&w.path("work"), "unrelated question");
    c.until(&worker, "waiting", |r| r["status"] == "waiting_input");
    director_text(&w, &mut c, &d, "quick", "finished");
    c.idle(&d);
    assert_eq!(titles(&w, 1), ["Director settled"]);
    answer(&mut c, &worker);
    c.idle(&worker);
    w.expect_prompt("another unrelated worker turn", "done separately");
    send(&mut c, &worker, "another unrelated worker turn");
    c.idle(&worker);
    quiet(&w, 1);
    // Passive session statistics are not new work.
    for _ in 0..3 {
        c.ok(
            "agents.control",
            json!({"id": d, "action": {"kind": "session_stats"}}),
        );
    }
    // An interrupted run is not a successful finish.
    w.expect_case("director", vec![working("interrupted work"),
        json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
        json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]})
    ]);
    send(&mut c, &d, "interrupted work");
    c.working(&d);
    c.ok("agents.interrupt", json!({"id": d}));
    c.idle(&d);
    quiet(&w, 1);
}

#[test]
fn ntfy_idle_waits_for_a_deep_delegate_and_rechecks_when_it_settles_without_a_director_turn() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);

    // Keep the parent busy while it delegates, then park it. This keeps
    // the descendant in the director's tree without running a relay turn.
    w.expect_case("worker", vec![working("parent holds open")]);
    let mut from_director = w.agent_client(&d);
    let parent = from_director.id(
        "agents.spawn",
        json!({"role":"worker", "name":"deep-parent", "cwd":w.path("work"), "task":"parent holds open"}),
    );
    c.working(&parent);
    question(&w, "worker", "deep question", "deep-color");
    let mut from_parent = w.agent_client(&parent);
    let delegate = from_parent.id(
        "agents.spawn",
        json!({"role":"worker", "name":"deep-delegate", "cwd":w.path("work"), "task":"deep question"}),
    );
    c.until(&delegate, "waiting for input", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "waiting_input"
    });
    c.working(&parent);
    c.ok("agents.stop", json!({"id":parent, "mode":"kill"}));

    // The director's successful finish cannot notify while a descendant is
    // active, even though its own row is idle.
    director_text(
        &w,
        &mut c,
        &d,
        "finish while delegate runs",
        "director is done",
    );
    c.idle(&d);
    quiet_for(&w, 0, Duration::from_millis(2500));
    answer(&mut c, &delegate);
    c.idle(&delegate);

    // Claim the descendant's owed result as the owner. That clears the final
    // pending route without producing another director turn.
    let result = c.ok("agents.wait", json!({"timeoutMs":1000}));
    let deliveries = result["deliveries"].as_array().unwrap();
    assert!(
        deliveries
            .iter()
            .any(|delivery| delivery["workerId"] == delegate)
    );
    assert_eq!(c.ok("agents.result", json!({"id":d}))["turn"], 1);
    assert_eq!(titles(&w, 1), ["Director settled"]);
    quiet(&w, 1);
}

#[test]
fn ntfy_restart_is_silent_about_old_results_and_requests_without_config_none_run() {
    let mut w = ntfy_world();
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);
    let director_dir = w.agent_dir(&d);
    let first_pid = common::pi_pid(&w, &d, 1);
    director_text(
        &w,
        &mut c,
        &d,
        "done before push was configured",
        "already done",
    );
    c.idle(&d);
    quiet(&w, 0);

    w.config(NTFY);
    w.restart();
    let mut c = w.client();
    common::wait_for_child_exit(first_pid);
    assert_eq!(c.row(&d)["lifecycle"]["state"], "interrupted");
    assert!(!director_dir.join("launch.2.json").exists());
    quiet(&w, 0);
    failed(&w, "director", "error after restart", "boom", false);
    send(&mut c, &d, "error after restart");
    assert_eq!(titles(&w, 1), ["Director error"]);
    c.idle(&d);
    let task = "question before restart";
    w.expect_case("director", vec![json!({
        "expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"extension_ui_request","method":"select","id":"restart-color","title":"Pick","options":["red","blue"]}}
        ]
    })]);
    send(&mut c, &d, task);
    assert_eq!(titles(&w, 2)[1], "Director needs input");
    let second_pid = common::pi_pid(&w, &d, 2);

    // Neither the old question nor the error is new after a restart, and
    // the dead question cannot be answered. Renaming alone is also silent.
    w.config(format!("{NTFY}[director]\nname = 'Demi'\n"));
    w.restart();
    let mut c = w.client();
    common::wait_for_child_exit(second_pid);
    let restored = c.row(&d);
    assert_eq!(restored["name"], "Demi");
    assert_eq!(restored["lifecycle"]["state"], "interrupted");
    assert_eq!(restored["openRequests"], 0);
    assert_eq!(c.ok("requests.list", json!({"agentId":d})), json!([]));
    assert_eq!(c.ok("agents.result", json!({"id":d}))["turn"], 2);
    assert!(!director_dir.join("launch.3.json").exists());
    quiet(&w, 2);

    let fresh = c.id("director.new", json!({}));
    assert_ne!(fresh, d);
    c.idle(&fresh);
    assert_eq!(c.row(&fresh)["name"], "Demi");
    director_text(
        &w,
        &mut c,
        &fresh,
        "settle a fresh turn",
        "settled after restart",
    );
    c.idle(&fresh);
    assert_eq!(titles(&w, 3)[2], "Director settled");
    assert_eq!(
        calls(&w)[2].body,
        "Demi: finished; no agents have work in progress."
    );
    let settled = c.ok("agents.result", json!({"id":fresh}));
    assert_eq!(settled["turn"], 1);
    assert_eq!(settled["text"], "settled after restart");
    assert_eq!(c.ok("agents.result", json!({"id":d}))["turn"], 2);
    assert!(director_dir.join("events.1.log").exists());
    assert!(director_dir.join("events.2.log").exists());
    assert!(!director_dir.join("launch.3.json").exists());
}

#[test]
fn ntfy_failed_curl_is_tried_once_per_transition_and_shutdown_reaps_a_hung_one() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);
    fs::write(w.path("curl-fail"), "").unwrap();
    question(&w, "director", "question with failing curl", "curl-color");
    send(&mut c, &d, "question with failing curl");
    titles(&w, 1);
    quiet(&w, 1);
    // The director and its question are untouched by the failed push.
    assert_eq!(c.row(&d)["status"], "waiting_input");
    answer(&mut c, &d);
    titles(&w, 2);
    assert_eq!(
        w.daemon_logs().matches("demid: ntfy push failed").count(),
        1,
        "{}",
        w.daemon_logs()
    );

    fs::remove_file(w.path("curl-fail")).unwrap();
    fs::write(w.path("curl-hang"), "").unwrap();
    failed(&w, "director", "error with hanging curl", "boom", false);
    send(&mut c, &d, "error with hanging curl");
    titles(&w, 3);
    let pid = Pid::from_raw(calls(&w)[2].pid);
    assert!(kill(pid, None).is_ok());
    c.ok("daemon.shutdown", json!({}));
    let mut daemon = w.daemon.take().unwrap();
    assert!(wait(|| daemon.try_wait().unwrap().is_some()));
    assert!(kill(pid, None).is_err(), "shutdown must kill and reap curl");
}
