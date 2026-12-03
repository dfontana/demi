//! Opt-in ntfy phone push (DESIGN §12) end to end: most tests put a fake
//! `curl` first on PATH. The multi-root case uses real curl against loopback
//! only; it has no route to an external server.
use super::desktop_cases::{answer, failed, question};
use super::*;
use common::pi_text_exchange;

#[allow(dead_code, reason = "these scenarios use only the PTY driver")]
#[path = "../common/pty.rs"]
mod pty;
use pty::TuiPty;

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
    for command in ["cat", "sleep", "sh", "jj"] {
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

struct HttpAlert {
    path: String,
    title: String,
    body: String,
}

struct LoopbackNtfy {
    address: std::net::SocketAddr,
    alerts: std::sync::mpsc::Receiver<HttpAlert>,
    stop: std::sync::mpsc::Sender<()>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackNtfy {
    fn bind() -> Self {
        use std::io::{BufRead, Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (alert_tx, alerts) = mpsc::channel();
        let (stop, stop_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("loopback ntfy accept: {error}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut input = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                input.read_line(&mut request).unwrap();
                let path = request
                    .split_ascii_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let mut title = String::new();
                let mut content_length = 0;
                loop {
                    let mut line = String::new();
                    input.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("title") {
                            title = value.trim().to_owned();
                        } else if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse::<usize>().unwrap();
                        }
                    }
                }
                assert!(content_length <= 4096, "unexpected loopback body size");
                let mut body = vec![0; content_length];
                input.read_exact(&mut body).unwrap();
                alert_tx
                    .send(HttpAlert {
                        path,
                        title,
                        body: String::from_utf8(body).unwrap(),
                    })
                    .unwrap();
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            }
        });
        Self {
            address,
            alerts,
            stop,
            server: Some(server),
        }
    }

    fn next(&self) -> HttpAlert {
        self.alerts
            .recv_timeout(Duration::from_secs(10))
            .expect("real curl did not post to the loopback ntfy server")
    }

    fn assert_quiet(&self, duration: Duration) {
        match self.alerts.recv_timeout(duration) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Ok(alert) => panic!("unexpected alert after daemon restart: {}", alert.title),
            Err(error) => panic!("loopback ntfy server stopped unexpectedly: {error}"),
        }
    }
}

impl Drop for LoopbackNtfy {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

fn use_real_curl_for_loopback(w: &World) -> bool {
    let Some(curl) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("curl"))
        .find(|path| path.is_absolute() && path.is_file())
    else {
        return false;
    };
    let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
    let wrapper = format!(
        "#!/bin/sh\nunset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy\nexport NO_PROXY='*' no_proxy='*'\nexec {} \"$@\"\n",
        quote(&curl)
    );
    let path = w.path("fake-bin/curl");
    fs::write(&path, wrapper).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    true
}

fn owner_tui(w: &World, extra: &[(&str, &str)]) -> TuiPty {
    let mut env = vec![("TERM", "xterm-256color")];
    env.extend_from_slice(extra);
    let mut tui = TuiPty::spawn(w, 28, 110, &env);
    tui.wait_for("director chat", WAIT, |p| p.shown("to director ·"));
    tui
}

#[test]
fn ntfy_skips_a_tui_turn_without_catchup_and_later_pushes_while_the_pty_is_open() {
    let mut w = ntfy_world();
    w.config(format!("{NTFY}settled_active_grace_seconds = 8\n"));
    w.expect_case(
        "director",
        vec![pi_text_exchange("from the editor", "visible in Demi")],
    );
    w.start();
    let mut cli = w.client();
    let d = ensure_director(&mut cli);
    let mut tui = owner_tui(&w, &[]);
    let mut inherited_tui = Client::connect(&w.runtime().join("demid.sock"));
    let hello = inherited_tui.ok(
        "hello",
        json!({
            "client": "tui", "protocolVersion": PROTOCOL_VERSION, "agentId":d,
        }),
    );
    assert!(
        !hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(demi_protocol::daemon::TUI_SETTLED_INPUT_CAPABILITY))
    );
    let input = json!({"settledInput":{"lastInputMonotonicMs":1}});
    assert!(
        inherited_tui
            .request("tui.presence", input.clone())
            .is_err()
    );
    assert!(cli.request("tui.presence", input.clone()).is_err());
    let mut hello_only = Client::connect(&w.runtime().join("demid.sock"));
    hello_only.ok(
        "hello",
        json!({"client":"tui", "protocolVersion": PROTOCOL_VERSION}),
    );
    assert!(
        hello_only.request("tui.presence", input).is_err(),
        "only the live owner event feed can report input"
    );

    director_text(&w, &mut cli, &d, "no input yet", "visible but inactive");
    assert_eq!(titles(&w, 1), ["Director settled"]);

    tui.key(b"ifrom the editor\r");
    tui.wait_for("result visible in Demi", WAIT, |p| {
        p.shown("visible in Demi")
    });
    cli.idle(&d);
    quiet(&w, 1); // Eligibility occurs inside the configured grace.
    quiet(&w, 1); // Cross the grace with the PTY still open; do not catch up.

    director_text(&w, &mut cli, &d, "new after grace", "notify now");
    assert_eq!(titles(&w, 2), ["Director settled", "Director settled"]);
    assert_eq!(
        calls(&w)[1].body,
        "director: finished; no agents have work in progress."
    );

    let mut passive = owner_tui(&w, &[]);
    tui.quit(); // The quit confirmation itself is input, but the view is gone.
    director_text(
        &w,
        &mut cli,
        &d,
        "after last active view quits",
        "passive view remains",
    );
    assert_eq!(titles(&w, 3)[2], "Director settled");
    passive.quit();
}

#[test]
fn ntfy_default_counts_any_owner_view_but_not_handoff_return_or_disconnect() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut cli = w.client();
    let d = ensure_director(&mut cli);
    let mut first = owner_tui(&w, &[]);
    let ready = w.path("editor-ready");
    let mut second = owner_tui(
        &w,
        &[
            (
                "EDITOR",
                "sh -c ': > \"$NTFY_EDITOR_READY\"; IFS= read -r line'",
            ),
            ("NTFY_EDITOR_READY", ready.to_str().unwrap()),
        ],
    );
    second.key(b"idraft in second view");
    second.wait_for("second owner's draft", WAIT, |p| {
        p.shown("draft in second view")
    });
    first.quit();
    director_text(&w, &mut cli, &d, "one view quit", "still an active view");
    cli.idle(&d);
    quiet(&w, 0);

    question(
        &w,
        "director",
        "question during activity",
        "attention-color",
    );
    send(&mut cli, &d, "question during activity");
    assert_eq!(titles(&w, 1), ["Director needs input"]);
    second.wait_for("Inbox title for live question", WAIT, |p| {
        p.output_contains(b"demi (1)")
    });
    answer(&mut cli, &d);
    cli.idle(&d);
    quiet(&w, 1);

    second.key(b"\x07"); // Ctrl+g hands the terminal to $EDITOR.
    assert!(
        wait(|| ready.is_file()),
        "external editor did not take the terminal"
    );
    director_text(
        &w,
        &mut cli,
        &d,
        "while terminal is borrowed",
        "handoff result",
    );
    assert_eq!(titles(&w, 2)[1], "Director settled");
    second.key(b"\r"); // finish read(1) in the editor, not input to Demi
    second.wait_for("terminal returned", WAIT, |p| p.shown("handoff result"));
    director_text(
        &w,
        &mut cli,
        &d,
        "after terminal return",
        "no new input on return",
    );
    assert_eq!(titles(&w, 3)[2], "Director settled");

    second.key(b"x");
    second.wait_for("active view before hangup", WAIT, |p| {
        p.shown("draft in second viewx")
    });
    second.hangup();
    quiet(&w, 3); // Losing the last active PTY doesn't replay either skipped turn.
    let mut replacement = owner_tui(&w, &[]);
    director_text(&w, &mut cli, &d, "after PTY hangup", "new passive view");
    assert_eq!(titles(&w, 4)[3], "Director settled");

    replacement.key(b"iurgent routes still work");
    replacement.wait_for("active replacement", WAIT, |p| {
        p.shown("urgent routes still work")
    });
    failed(&w, "director", "active failure", "internal details", true);
    send(&mut cli, &d, "active failure");
    assert_eq!(titles(&w, 5)[4], "Director error");
    cli.idle(&d);
    failed(
        &w,
        "director",
        "active limit",
        "You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min.",
        false,
    );
    send(&mut cli, &d, "active limit");
    assert_eq!(titles(&w, 6)[5], "Director rate limited");
    quiet(&w, 6);
    replacement.quit();
}

#[test]
fn ntfy_tui_can_report_and_clear_attention_while_a_command_is_in_flight() {
    let mut w = ntfy_world();
    w.config(format!("{NTFY}settled_active_grace_seconds = 8\n"));
    let compact = w.pi_gate("hold the TUI's command worker during terminal handoff");
    w.expect_case("director", vec![json!({"expect":{"type":"compact"},"emit":[
        {"record":{"type":"compaction_start","reason":"manual"}},
        {"wait":compact.path()},
        {"record":{"type":"compaction_end","reason":"manual","aborted":false,"willRetry":false,"result":{"summary":"done","tokensBefore":10,"estimatedTokensAfter":2}}},
        {"reply":{"success":true,"data":{"tokensBefore":10,"estimatedTokensAfter":2}}}
    ]})]);
    w.start();
    let mut cli = w.client();
    let ready = w.path("editor-ready");
    let mut tui = owner_tui(
        &w,
        &[
            (
                "EDITOR",
                "sh -c ': > \"$NTFY_EDITOR_READY\"; IFS= read -r line'",
            ),
            ("NTFY_EDITOR_READY", ready.to_str().unwrap()),
        ],
    );
    let peer = cli.id("director.create", json!({"name":"peer"}));
    tui.key(b"i/compact\r");
    let compact_reply = compact.wait_for_peer();
    tui.wait_for("active compact", WAIT, |p| p.shown("Compacting director"));
    // Let the input that started /compact expire, while that command stays
    // blocked. Only the new input while the host is busy can suppress now.
    quiet_for(&w, 0, Duration::from_secs(9));

    tui.key(b"typing during compact");
    tui.wait_for("draft during compact", WAIT, |p| {
        p.shown("typing during compact")
    });
    director_text(
        &w,
        &mut cli,
        &peer,
        "while active",
        "peer result suppressed",
    );
    cli.idle(&peer);
    quiet(&w, 0);

    tui.key(b"\x07");
    assert!(
        wait(|| ready.is_file()),
        "external editor did not take the terminal"
    );
    director_text(
        &w,
        &mut cli,
        &peer,
        "while editor active",
        "peer result should push",
    );
    assert_eq!(titles(&w, 1), ["Director settled"]);
    assert!(calls(&w)[0].body.starts_with("peer: "));
    tui.key(b"\r");
    compact_reply.release();
    tui.wait_for("compaction reply after return", WAIT, |p| {
        p.shown("Compacted director")
    });
    tui.quit();
}

#[test]
fn ntfy_zero_grace_preserves_an_eligible_push_from_the_tui() {
    let mut w = ntfy_world();
    w.config(format!("{NTFY}settled_active_grace_seconds = 0\n"));
    w.expect_case(
        "director",
        vec![pi_text_exchange("always notify", "zero grace result")],
    );
    w.start();
    let mut tui = owner_tui(&w, &[]);
    tui.key(b"ialways notify\r");
    tui.wait_for("zero grace result", WAIT, |p| p.shown("zero grace result"));
    assert_eq!(titles(&w, 1), ["Director settled"]);
    tui.quit();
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
fn ntfy_peer_roots_are_independent_over_loopback_and_restart_is_silent() {
    let loopback = LoopbackNtfy::bind();
    let mut w = ntfy_world();
    if !use_real_curl_for_loopback(&w) {
        eprintln!("skipping: needs curl on PATH");
        return;
    }
    w.config(format!(
        "[notify.ntfy]\nserver_url = 'http://{}/prefix/'\ntopic = 'test-topic'\n",
        loopback.address
    ));
    w.start();
    let mut owner = w.client();
    let primary = ensure_director(&mut owner);
    let primary_task = "primary remains busy";
    let primary_gate = routing_gate(&w, "director", primary_task, "primary finished");
    let peer_task = "peer asks a question";
    let peer_seed = format!(
        "Director-provided starting task for this independent thread (not an owner message):\n\n{peer_task}"
    );
    let capture =
        include_str!("../../../../fixtures/pi/pi-ext-ui-select-answer-then-abort-pending.jsonl");
    let mut dialog = common::pi_capture(capture, "out", |record| record["method"] == "select");
    dialog["id"] = json!("peer-question");
    w.expect_case(
        "director",
        vec![json!({
            "expect":{"type":"prompt","message":peer_seed,"streamingBehavior":"steer"},
            "emit":[
                {"reply":{"success":true,"data":{"disposition":"started"}}},
                {"record":{"type":"agent_start"}},
                {"record":dialog}
            ]
        })],
    );

    // The primary is still in a model turn when the peer opens its own
    // request. That attention must reach the shared ntfy sink immediately.
    send(&mut owner, &primary, primary_task);
    owner.working(&primary);
    let mut from_primary = w.agent_client(&primary);
    let peer = from_primary.id("director.create", json!({"name":"Peer", "task":peer_task}));
    owner.until(&peer, "peer question", |row| {
        row["status"] == "waiting_input" && row["openRequests"] == 1
    });
    let peer_question = loopback.next();
    assert_eq!(peer_question.path, "/prefix/test-topic");
    assert_eq!(peer_question.title, "Director needs input");
    assert_eq!(peer_question.body, "Peer: waiting for your answer in Demi.");
    assert!(owner.ok("agents.result", json!({"id":primary})).is_null());

    // The primary's own success is notified while the unrelated peer remains
    // blocked on its question; peer state neither delays nor consumes its idle.
    primary_gate.release();
    owner.idle(&primary);
    let primary_idle = loopback.next();
    assert_eq!(primary_idle.path, "/prefix/test-topic");
    assert_eq!(primary_idle.title, "Director settled");
    assert_eq!(
        primary_idle.body,
        "director: finished; no agents have work in progress."
    );
    assert_eq!(owner.row(&peer)["status"], "waiting_input");

    let primary_pid = common::pi_pid(&w, &primary, 1);
    let peer_pid = common::pi_pid(&w, &peer, 1);
    w.restart();
    let mut owner = w.client();
    common::wait_for_child_exit(primary_pid);
    common::wait_for_child_exit(peer_pid);
    assert_eq!(owner.row(&primary)["lifecycle"]["state"], "interrupted");
    assert_eq!(owner.row(&peer)["lifecycle"]["state"], "interrupted");
    loopback.assert_quiet(Duration::from_secs(5));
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
