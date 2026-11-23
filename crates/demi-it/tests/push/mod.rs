//! Opt-in ntfy phone push (DESIGN §12) end to end: a fake `curl` first on
//! PATH records every call, so nothing reaches the network or the real curl.
use super::*;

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
    let path = std::env::var("PATH").unwrap_or_default();
    w.extra_env
        .push(("PATH".into(), format!("{}:{path}", bin.display())));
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

fn answer(c: &mut Client, id: &str) {
    c.until(id, "waiting", |r| r["status"] == "waiting_input");
    let request = c.ok("requests.list", json!({"agentId": id}))[0]["id"].clone();
    c.ok(
        "requests.respond",
        json!({"requestId": request, "response": {"kind": "elicitation",
            "response": {"action": "accept", "content": {"answer": "red"}}}}),
    );
}

#[test]
fn ntfy_pushes_director_attention_once_with_fixed_text_and_curl_arguments() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);

    // A worker's failure is not director attention.
    let worker = spawn_script(&mut c, &w, "failing", "fail", json!({"error":"boom"}));
    c.idle(&worker);
    c.ok(
        "agents.send",
        json!({"id": d, "text": ask("select", json!({}))}),
    );
    assert_eq!(titles(&w, 1), ["Director needs input"]);
    answer(&mut c, &d);
    assert_eq!(titles(&w, 2)[1], "Director settled");

    // A failed retry and its settlement are one error; a later question is
    // still new attention, then the turn's successful finish.
    let retry =
        json!({"retry": {"initial_error": "network error", "final_error": "network error"}});
    c.ok("agents.send", json!({"id": d, "text": fake(retry)}));
    assert_eq!(titles(&w, 3)[2], "Director error");
    c.idle(&d);
    c.ok(
        "agents.send",
        json!({"id": d, "text": ask("select", json!({}))}),
    );
    assert_eq!(titles(&w, 4)[3], "Director needs input");
    answer(&mut c, &d);
    assert_eq!(titles(&w, 5)[4], "Director settled");

    let limit =
        json!({"error": "You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min."});
    c.ok("agents.send", json!({"id": d, "text": fake(limit)}));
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
    let worker = c.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "waiting", |r| r["status"] == "waiting_input");
    c.ok("agents.send", json!({"id": d, "text": "quick"}));
    c.idle(&d);
    assert_eq!(titles(&w, 1), ["Director settled"]);
    answer(&mut c, &worker);
    c.idle(&worker);
    c.ok(
        "agents.send",
        json!({"id":worker, "text":"another unrelated worker turn"}),
    );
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
    let slow = json!({"reply": "slow", "chunks": 1, "delay_ms": 4000});
    c.ok("agents.send", json!({"id": d, "text": fake(slow)}));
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

    // The first worker is an idle parent; its own child is deep in the tree.
    // Stop the parent while the child runs so the result can be claimed by the
    // owner without starting another agent or director turn.
    //
    // The child's question is pushed to the idle parent, which would otherwise
    // settle a relay turn whenever it liked and wake the director with it -
    // turning "the director has exactly one turn" into a race with this kill.
    // The parent's own turn never ends, so it is deep in the relay when it
    // dies: the row returns to pending, no relay result exists, and the
    // director stays at the one turn the owner's send gave it.
    let relay = json!({"reply": "relaying", "chunks": 1, "delay_ms": 600_000});
    let parent_script = w.path("idle-parent.jsonl");
    fs::write(&parent_script, format!("{relay}\n")).unwrap();
    let mut from_director = w.agent_client(&d);
    let parent = from_director.id(
        "agents.spawn",
        json!({"role":"worker", "name":"idle-parent", "cwd":w.path("work"),
            "env":{"DEMI_FAKE_SCRIPT":parent_script}}),
    );
    c.idle(&parent);
    let task = ask("select", json!({}));
    let mut from_parent = w.agent_client(&parent);
    let delegate = from_parent.id(
        "agents.spawn",
        json!({"role":"worker", "name":"deep-delegate", "cwd":w.path("work"), "task":task}),
    );
    c.until(&delegate, "waiting for input", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "waiting_input"
    });
    c.working(&parent);
    c.ok("agents.stop", json!({"id":parent, "mode":"kill"}));

    // The director's successful finish cannot notify while a descendant is
    // active, even though its own row is idle.
    c.ok(
        "agents.send",
        json!({"id":d, "text":"finish while delegate runs"}),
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
    c.ok(
        "agents.send",
        json!({"id": d, "text": "done before push was configured"}),
    );
    c.idle(&d);
    quiet(&w, 0);

    w.config(NTFY);
    w.restart();
    let mut c = w.client();
    quiet(&w, 0);
    c.ok(
        "agents.send",
        json!({"id": d, "text": fake(json!({"error": "boom"}))}),
    );
    assert_eq!(titles(&w, 1), ["Director error"]);
    c.idle(&d);
    c.ok(
        "agents.send",
        json!({"id": d, "text": ask("select", json!({}))}),
    );
    assert_eq!(titles(&w, 2)[1], "Director needs input");

    // Neither the open question nor the old error is new after a restart,
    // and the dead request expires. A fresh explicit send can settle and push
    // under the renamed director identity.
    w.config(format!("{NTFY}[director]\nname = 'Demi'\n"));
    w.restart();
    let mut c = w.client();
    quiet(&w, 2);
    assert_eq!(c.row(&d)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.row(&d)["openRequests"], 0);
    assert_eq!(c.ok("requests.list", json!({"agentId":d})), json!([]));
    // The old turn was interrupted by restart; use a fresh named director for
    // a new successful-settlement notification rather than resuming its dead
    // dialog as though it were still answerable.
    let fresh = c.id("director.new", json!({}));
    assert_eq!(c.row(&fresh)["name"], "Demi");
    c.ok(
        "agents.send",
        json!({"id": fresh, "text": fake(json!({"reply":"settled after restart"}))}),
    );
    assert_eq!(titles(&w, 3)[2], "Director settled");
    assert_eq!(
        calls(&w)[2].body,
        "Demi: finished; no agents have work in progress."
    );
}

#[test]
fn ntfy_failed_curl_is_tried_once_per_transition_and_shutdown_reaps_a_hung_one() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);
    fs::write(w.path("curl-fail"), "").unwrap();
    c.ok(
        "agents.send",
        json!({"id": d, "text": ask("select", json!({}))}),
    );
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
    c.ok(
        "agents.send",
        json!({"id": d, "text": fake(json!({"error": "boom"}))}),
    );
    titles(&w, 3);
    let pid = Pid::from_raw(calls(&w)[2].pid);
    assert!(kill(pid, None).is_ok());
    c.ok("daemon.shutdown", json!({}));
    let mut daemon = w.daemon.take().unwrap();
    assert!(wait(|| daemon.try_wait().unwrap().is_some()));
    assert!(kill(pid, None).is_err(), "shutdown must kill and reap curl");
}
