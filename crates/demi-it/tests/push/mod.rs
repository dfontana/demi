//! Opt-in ntfy phone push end to end: most tests put a fake
//! `curl` first on PATH. The multi-root case uses real curl against loopback
//! only; it has no route to an external server.
use super::desktop_cases::{answer, failed, question};
use super::*;
use common::pi_text_exchange;

use crate::pty::{self, TuiPty};

mod attention;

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
pub(crate) fn ntfy_world() -> World {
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
    for command in ["cat", "sleep", "sh", "jj", "python3", "node"] {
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

/// Count completed periodic evaluations, not a guess at scheduler latency.
/// Discount an in-flight pass, then require a baseline and three more passes
/// (100 ms * 20 per interval on the test settle clock). A recorded pass
/// also requires every spawned publication task to have finished.
pub(crate) fn through_settle(w: &World) {
    let passes = || {
        w.daemon_logs()
            .matches("demi-it: push sweep drained")
            .count()
    };
    let before = passes();
    assert!(wait(|| passes() >= before + 5), "{}", w.daemon_logs());
}

fn quiet(w: &World, n: usize) {
    through_settle(w);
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

pub(crate) struct HttpAlert {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) headers: Vec<(String, String)>,
    response: std::sync::mpsc::Sender<u16>,
}

impl HttpAlert {
    pub(crate) fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers.iter().filter_map(move |(key, value)| {
            key.eq_ignore_ascii_case(name).then_some(value.as_str())
        })
    }

    pub(crate) fn respond(&self, status: u16) {
        self.response
            .send(status)
            .expect("loopback ntfy response receiver");
    }
}

pub(crate) struct LoopbackNtfy {
    pub(crate) address: std::net::SocketAddr,
    alerts: std::sync::mpsc::Receiver<HttpAlert>,
    stop: std::sync::mpsc::Sender<()>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackNtfy {
    pub(crate) fn bind() -> Self {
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
                let method = request
                    .split_ascii_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let mut headers = Vec::new();
                let mut content_length = 0;
                loop {
                    let mut line = String::new();
                    input.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        let value = value.trim().to_owned();
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.parse::<usize>().unwrap();
                        }
                        headers.push((name.to_owned(), value));
                    }
                }
                assert!(content_length <= 4096, "unexpected loopback body size");
                let mut body = vec![0; content_length];
                input.read_exact(&mut body).unwrap();
                let title = headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("title"))
                    .map_or_else(String::new, |(_, value)| value.clone());
                let (response, response_rx) = mpsc::channel();
                alert_tx
                    .send(HttpAlert {
                        method,
                        path,
                        title,
                        body: String::from_utf8(body).unwrap(),
                        headers,
                        response,
                    })
                    .unwrap();
                let status = loop {
                    match response_rx.recv_timeout(Duration::from_millis(5)) {
                        Ok(status) => break Some(status),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if stop_rx.try_recv().is_ok() {
                                break None;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break None,
                    }
                };
                let Some(status) = status else { break };
                let reason = match status {
                    200 => "OK",
                    201 => "Created",
                    503 => "Service Unavailable",
                    _ => "Test Response",
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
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

    pub(crate) fn next(&self) -> HttpAlert {
        let alert = self.next_held();
        alert.respond(200);
        alert
    }

    /// Observe a request without replying, allowing the caller to prove that
    /// the publication RPC does not wait for the network attempt.
    pub(crate) fn next_held(&self) -> HttpAlert {
        self.alerts
            .recv_timeout(Duration::from_secs(10))
            .expect("real curl did not post to the loopback ntfy server")
    }

    pub(crate) fn assert_quiet(&self) {
        match self.alerts.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Ok(alert) => panic!("unexpected loopback ntfy alert: {}", alert.title),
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

pub(crate) fn use_real_curl_for_loopback(w: &World) -> bool {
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

fn primary_general(tui: &TuiPty) -> bool {
    tui.shown("General") && tui.shown("To director  ")
}

fn owner_tui(w: &World, extra: &[(&str, &str)]) -> TuiPty {
    let mut env = vec![("TERM", "xterm-256color")];
    env.extend_from_slice(extra);
    let mut tui = TuiPty::spawn(w, 28, 110, &env);
    tui.wait_for("primary director General", WAIT, primary_general);
    tui
}

#[test]
fn ntfy_only_observes_owner_feed_input_and_recovers_after_pty_hangup() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut cli = w.client();
    let d = ensure_director(&mut cli);
    let mut first = owner_tui(&w, &[]);
    let mut second = owner_tui(&w, &[]);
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
    let peer = cli.id("director.create", json!({"name":"Peer"}));

    w.expect_case(
        "director",
        vec![pi_text_exchange(
            "from second view",
            "visible in both views",
        )],
    );
    second.key(b"ifrom second view\r");
    second.wait_for(
        "result from the second view, focused on primary",
        WAIT,
        |p| p.shown("visible in both views") && primary_general(p),
    );
    cli.idle(&d);
    director_text(&w, &mut cli, &peer, "another root", "peer settled unseen");
    assert!(
        wait(|| {
            let result = cli.ok("agents.result", json!({"id":peer}));
            result["status"] == "done" && result["text"] == "peer settled unseen"
        }),
        "the peer root must actually settle before the quiet window"
    );
    cli.idle(&peer);
    // Both roots have a new settlement. Only the second PTY typed, and its
    // input suppresses even the independent peer neither view is focused on.
    // A detached late publish could outlive all the tracked sweep tasks.
    quiet_for(&w, 1, Duration::from_secs(5));
    assert!(primary_general(&second));

    second.hangup();
    director_text(&w, &mut cli, &peer, "after PTY hangup", "new peer result");
    assert_eq!(titles(&w, 2), ["Director settled", "Director settled"]);
    assert_eq!(
        calls(&w)[1].body,
        "Peer: finished; no agents have work in progress."
    );
    first.wait_for("passive view still on primary", WAIT, |p| {
        p.shown("visible in both views") && primary_general(p)
    });
    first.quit();
}

#[test]
fn ntfy_tui_reports_fresh_input_and_clear_on_its_feed_during_compact() {
    use nix::sys::time::TimeValLike;
    use nix::time::{ClockId, clock_gettime};

    let monotonic_ms = || {
        u64::try_from(
            clock_gettime(ClockId::CLOCK_MONOTONIC)
                .unwrap()
                .num_milliseconds(),
        )
        .unwrap()
    };
    let w = World::new();
    let peer = pty::ScriptedPeer::start(&w, "compact-input");
    let ready = w.path("editor-ready");
    let mut tui = TuiPty::spawn(
        &w,
        28,
        110,
        &[
            ("TERM", "xterm-256color"),
            (
                "EDITOR",
                "sh -c ': > \"$NTFY_EDITOR_READY\"; IFS= read -r line'",
            ),
            ("NTFY_EDITOR_READY", ready.to_str().unwrap()),
        ],
    );
    tui.wait_for("scripted w1 General", WAIT, |p| {
        p.shown("General") && p.shown("To w1  ")
    });
    // A protocol reply is never a keystroke. Exercise a late fragment,
    // explicit cancellation and an oversized string on the real input path.
    tui.send(b"\x1b]99;i=unused:p=?;");
    tui.collect(Duration::from_millis(80));
    tui.send(b"iq\r\x1b\\\x1b]5522;id=stale;ignored\x18\x1b[?5522;2$y");
    tui.send(b"\x1b]72;t=r:x=2;");
    tui.send(&vec![b'q'; 270 * 1024]);
    tui.send(b"\x1b\\");
    tui.collect(Duration::from_millis(350));
    assert!(
        peer.input_frames().is_empty(),
        "a reply advanced input presence"
    );
    assert!(peer.sent().is_empty());
    tui.send(b"i/compact\r");
    tui.wait_for("compact request held by the peer", WAIT, |p| {
        p.shown("Compacting w1") && peer.call_count("agents.compact") == 1
    });

    // The compact receipt is gated. Any eligible tick strictly after this
    // cutoff cannot be the /compact input, even if its frame arrived late.
    let cutoff = monotonic_ms();
    assert!(wait(|| monotonic_ms() > cutoff));
    tui.key(b"typing during compact");
    tui.wait_for("draft during compact", WAIT, |p| {
        p.shown("typing during compact")
    });
    let presence = |tick: Value| {
        json!({
            "jsonrpc":"2.0", "method":"tui.presence",
            "params":{"settledInput":{"lastInputMonotonicMs":tick}},
        })
    };
    let input_tick = |frame: &Value| {
        frame["params"]["settledInput"]["lastInputMonotonicMs"]
            .as_u64()
            .filter(|&tick| *frame == presence(json!(tick)))
    };
    assert!(
        wait(|| peer
            .input_frames()
            .iter()
            .any(|frame| { input_tick(frame).is_some_and(|tick| tick > cutoff) })),
        "no fresh input notification on the subscribed socket: {:?}",
        peer.input_frames()
    );

    tui.key(b"\x07"); // Ctrl+g hands the terminal to $EDITOR.
    assert!(
        wait(|| ready.is_file()),
        "external editor did not take the terminal"
    );
    assert!(
        wait(|| peer.input_frames().last() == Some(&presence(Value::Null))),
        "no clear notification on the subscribed socket: {:?}",
        peer.input_frames()
    );

    let through_clear = peer.input_frames().len();
    tui.key(b"\r"); // return from the editor before expecting a repaint
    peer.release();
    tui.wait_for("compaction receipt after return", WAIT, |p| {
        p.shown("Compacted w1")
    });
    // The next deliberate input fences the passive return on the same socket.
    // An extra report from the handoff/return would precede this newer tick.
    let returned = monotonic_ms();
    assert!(wait(|| monotonic_ms() > returned));
    tui.key(b"x");
    assert!(wait(|| peer.input_frames().len() > through_clear));
    assert!(
        input_tick(&peer.input_frames()[through_clear]).is_some_and(|tick| tick > returned),
        "the first report after clear should be the new key, not editor return: {:?}",
        peer.input_frames()
    );
    assert_eq!(peer.call_count("agents.compact"), 1);
    assert_eq!(
        peer.call_count("events.subscribe"),
        1,
        "input and clear used the same live feed"
    );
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
    w.start_with_checks();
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
    w.start_with_checks();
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
    w.start_with_checks();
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
    w.stop_daemon();
    w.start_with_checks();
    let mut owner = w.client();
    common::wait_for_child_exit(primary_pid);
    common::wait_for_child_exit(peer_pid);
    assert_eq!(owner.row(&primary)["lifecycle"]["state"], "interrupted");
    assert_eq!(owner.row(&peer)["lifecycle"]["state"], "interrupted");
    through_settle(&w);
    loopback.assert_quiet();
}

#[test]
fn ntfy_human_parented_question_does_not_delay_an_unrelated_directors_idle() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start_with_checks();
    let mut c = w.client();
    let d = ensure_director(&mut c);
    // This human-parented worker needs the owner directly. Its question is
    // outside the director's tree and should not block that tree's idle.
    question(&w, "worker", "unrelated question", "unrelated-color");
    let worker = c.spawn(&w.path("work"), "unrelated question");
    c.until(&worker, "waiting", |r| r["status"] == "waiting_input");
    assert_eq!(titles(&w, 1), ["Agent needs input"]);
    assert_eq!(calls(&w)[0].body, "Open Inbox in Demi.");
    director_text(&w, &mut c, &d, "quick", "finished");
    c.idle(&d);
    assert_eq!(titles(&w, 2), ["Agent needs input", "Director settled"]);
    let original = c.ok("agents.result", json!({"id":d}));
    assert_eq!(original["turn"], 1);
    answer(&mut c, &worker);
    c.idle(&worker);
    assert_eq!(c.ok("agents.result", json!({"id":worker}))["text"], "red");
    w.expect_prompt("another unrelated worker turn", "done separately");
    send(&mut c, &worker, "another unrelated worker turn");
    c.idle(&worker);
    let unrelated = c.ok("agents.result", json!({"id":worker}));
    assert_eq!(unrelated["turn"], 2);
    assert_eq!(unrelated["text"], "done separately");

    // Keep actual stats and abort RPC/codec traffic, while the service test
    // observes rearming decisions through the full debounce window.
    let stats = c.ok(
        "agents.control",
        json!({"id":d,"action":{"kind":"session_stats"}}),
    );
    assert_eq!(stats["kind"], "session_stats");
    assert_eq!(c.ok("agents.result", json!({"id":d})), original);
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
    let aborted = c.ok("agents.result", json!({"id":d}));
    assert_eq!(aborted["turn"], 2);
    assert_eq!(aborted["status"], "aborted");

    director_text(&w, &mut c, &d, "new successful turn", "finished again");
    c.idle(&d);
    let fresh = c.ok("agents.result", json!({"id":d}));
    assert_eq!(fresh["turn"], 3);
    assert_eq!(fresh["status"], "done");
    assert_eq!(fresh["text"], "finished again");
    assert_eq!(
        titles(&w, 3),
        ["Agent needs input", "Director settled", "Director settled"]
    );
}

#[test]
fn ntfy_idle_waits_for_a_deep_delegate_and_rechecks_after_the_owner_claim() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);

    // Keep the parent busy while it delegates, then kill its process. This
    // keeps the descendant in the tree without running a relay turn.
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
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "stopped");
    assert_eq!(titles(&w, 1), ["Agent needs input"], "lost parent");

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
    let first_result = c.ok("agents.result", json!({"id":d}));
    assert_eq!(first_result["turn"], 1);
    assert_eq!(first_result["text"], "director is done");

    // The delegated branch remains with the director. Answer Once delivers
    // the settled decision, but that separate turn doesn't claim the debt.
    let requests = c.ok("requests.list", json!({"agentId":delegate}));
    assert_eq!(requests.as_array().unwrap().len(), 1, "{requests}");
    let request_id = requests[0]["id"].as_str().unwrap();
    let note = format!(
        "The owner answered once. You still coordinate lead {parent}. This is a settled decision, not a pending request or new instruction.\n<project-decision request=\"{request_id}\" agent=\"{delegate}\">1. red — Choose red.</project-decision>"
    );
    let mut decision = pi_text_exchange(&note, "Noted the settled decision");
    decision["expect"]["streamingBehavior"] = json!("followUp");
    w.expect_case("director", vec![decision]);
    answer(&mut c, &delegate);
    c.idle(&delegate);
    let mut root_result = Value::Null;
    common::until(|| {
        root_result = c.ok("agents.result", json!({"id":d}));
        root_result["turn"] == 2
    });
    assert_eq!(root_result["text"], "Noted the settled decision");

    // Observe the exact durable debt before and after the one real pre-claim
    // window. A public Idle row alone doesn't prove anything is still owed.
    let read_delivery = || {
        sql(
            &w,
            &format!(
                "SELECT r.id, state FROM turn_results r JOIN result_routes route ON route.result_id=r.id WHERE worker_id='{delegate}' AND parent_id='{parent}' AND launch_n=1 AND turn=1"
            ),
        )
    };
    let pending = read_delivery();
    assert_eq!(pending.as_array().unwrap().len(), 1, "{pending}");
    let delivery_id = pending[0][0].as_str().unwrap();
    assert_eq!(pending, json!([[delivery_id, "pending"]]));
    quiet_for(&w, 1, Duration::from_millis(2500));
    assert_eq!(read_delivery(), pending);

    let result = c.ok("agents.wait", json!({"ids":[delegate],"timeoutMs":1000}));
    let deliveries = result["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 1, "only the selected delegate is claimed");
    assert_eq!(deliveries[0]["id"], delivery_id);
    assert_eq!(deliveries[0]["workerId"], delegate);
    assert_eq!(deliveries[0]["parentId"], parent);
    assert_eq!(deliveries[0]["turn"], 1);
    assert_eq!(deliveries[0]["status"], "done");
    assert_eq!(deliveries[0]["text"], "red");
    // No state-changing director RPC intervenes between claim and curl.
    assert_eq!(titles(&w, 2), ["Agent needs input", "Director settled"]);
    assert_eq!(
        calls(&w)[1].body,
        "director: finished; no agents have work in progress."
    );
    assert_eq!(read_delivery(), json!([[delivery_id, "claimed"]]));
    assert_eq!(c.ok("agents.result", json!({"id":d})), root_result);
}

fn settle_before_push_is_configured(w: &World, c: &mut Client, id: &str) {
    director_text(w, c, id, "done before push was configured", "already done");
    c.idle(id);
    let done = c.ok("agents.result", json!({"id":id}));
    assert_eq!(done["turn"], 1);
    assert_eq!(done["status"], "done");
    assert_eq!(done["text"], "already done");
}

#[test]
fn ntfy_requires_config_to_push_a_completed_turn() {
    let mut w = ntfy_world();
    w.start_with_checks();
    let mut c = w.client();
    let d = ensure_director(&mut c);
    settle_before_push_is_configured(&w, &mut c, &d);
    // Exercise the real daemon's absent-config default across the idle settle
    // horizon, not just a PushService with its config already set to None.
    quiet(&w, 0);

    // Only after observing silence, prove the same private PATH's recorder
    // runs and writes to this World's log. No real curl is on that PATH.
    let args = [
        "--header",
        "Title: recorder check",
        "--url",
        "http://127.0.0.1/recorder-check",
    ];
    let output = w
        .cmd("curl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"200");
    let recorded = calls(&w);
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].args, args);
}

#[test]
fn ntfy_restart_is_silent_about_old_results_and_requests() {
    let mut w = ntfy_world();
    w.start();
    let mut c = w.client();
    let d = ensure_director(&mut c);
    let director_dir = w.agent_dir(&d);
    let first_pid = common::pi_pid(&w, &d, 1);
    settle_before_push_is_configured(&w, &mut c, &d);

    w.config(NTFY);
    w.stop_daemon();
    w.start_with_checks();
    let mut c = w.client();
    common::wait_for_child_exit(first_pid);
    assert_eq!(c.row(&d)["lifecycle"]["state"], "interrupted");
    failed(&w, "director", "error after restart", "boom", false);
    assert!(!director_dir.join("launch.2.json").exists());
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
    assert_eq!(titles(&w, 2), ["Director error", "Director needs input"]);
    let second_pid = common::pi_pid(&w, &d, 2);

    // Neither the old question nor the error is new after a restart, and
    // the dead question cannot be answered. Renaming alone is also silent.
    w.config(format!("{NTFY}[director]\nname = 'Demi'\n"));
    w.stop_daemon();
    w.start_with_checks();
    let mut c = w.client();
    common::wait_for_child_exit(second_pid);
    let restored = c.row(&d);
    assert_eq!(restored["name"], "Demi");
    assert_eq!(restored["lifecycle"]["state"], "interrupted");
    assert_eq!(restored["openRequests"], 0);
    assert_eq!(c.ok("requests.list", json!({"agentId":d})), json!([]));
    let historical = c.ok("agents.result", json!({"id":d}));
    assert_eq!(historical["turn"], 2);
    // One actual startup observation; check all historical keys separately
    // against a fresh PushService's snapshot of a reopened registry.
    quiet(&w, 2);
    assert!(!director_dir.join("launch.3.json").exists());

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
    assert_eq!(
        titles(&w, 3),
        ["Director error", "Director needs input", "Director settled"]
    );
    assert_eq!(
        calls(&w)[2].body,
        "Demi: finished; no agents have work in progress."
    );
    let settled = c.ok("agents.result", json!({"id":fresh}));
    assert_eq!(settled["turn"], 1);
    assert_eq!(settled["text"], "settled after restart");
    assert_eq!(c.ok("agents.result", json!({"id":d})), historical);
    assert!(director_dir.join("events.1.log").exists());
    assert!(director_dir.join("events.2.log").exists());
    assert!(!director_dir.join("launch.3.json").exists());
}

#[test]
fn ntfy_failed_curl_is_tried_once_per_transition_and_shutdown_reaps_a_hung_one() {
    let mut w = ntfy_world();
    w.config(NTFY);
    w.start_with_checks();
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
