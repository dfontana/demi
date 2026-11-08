//! Drives `demi-fake-pi` over pipes and checks the S3 behaviours Demi relies
//! on. Every record it prints must also decode through `PiCodec` without
//! falling back to `Raw`.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use demi_adapters::pi::{Decoded, PiCodec};
use demi_protocol::agent::UsageSnapshot;
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::{AgentId, Timestamp};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_demi-fake-pi");

#[test]
fn entries_keep_branches_and_compaction_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let records = [
        json!({"type":"session","id":"s","version":3}),
        json!({"type":"message","id":"u","parentId":null,"message":{"role":"user","content":"original"}}),
        json!({"type":"message","id":"abandoned","parentId":"u","message":{"role":"assistant","content":[{"type":"text","text":"abandoned"}]}}),
        json!({"type":"message","id":"branch","parentId":"u","message":{"role":"user","content":"active"}}),
        json!({"type":"custom","id":"custom","parentId":"branch","customType":"test","data":{}}),
    ];
    std::fs::write(
        &path,
        records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let mut f = Fake::start(Some(&path), None);
    let original_messages = assert_message_views(&mut f);
    assert_eq!(original_messages.len(), 3, "includes abandoned assistant");
    f.send(json!({"id":"e","type":"get_entries","since":"u"}));
    let data = f.response("e")["data"].clone();
    assert_eq!(data["entries"].as_array().unwrap().len(), 3);
    assert_eq!(data["leafId"], "custom");
    f.send(json!({"id":"bad","type":"get_entries","since":"missing"}));
    assert_eq!(f.response("bad")["error"], "Entry not found: missing");
    f.send(json!({"id":"c","type":"compact"}));
    f.response("c");
    assert_eq!(assert_message_views(&mut f), original_messages);
    f.send(json!({"id":"raw","type":"get_entries"}));
    let raw = f.response("raw")["data"].clone();
    assert_eq!(raw["entries"].as_array().unwrap().len(), 5);
    assert!(raw.to_string().contains("original"));
    assert_eq!(f.close(), 0);
    let mut reopened = Fake::start(Some(&path), None);
    reopened.send(json!({"id":"again","type":"get_entries"}));
    assert_eq!(reopened.response("again")["data"], raw);
    assert_eq!(assert_message_views(&mut reopened), original_messages);
    assert_eq!(reopened.close(), 0);
}

struct Fake {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    codec: PiCodec,
    seen: Vec<Value>,
    usages: Vec<UsageSnapshot>,
    _home: tempfile::TempDir,
}

impl Fake {
    fn start(session: Option<&Path>, script: Option<&Path>) -> Fake {
        Self::start_with_args(session, script, &[])
    }

    fn start_with_args(session: Option<&Path>, script: Option<&Path>, args: &[&str]) -> Fake {
        let home = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(BIN);
        cmd.args(["--mode", "rpc", "--extension", "/fake/bridge/index.ts"])
            .args(args)
            .env_clear()
            .env("HOME", home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(s) = session {
            cmd.arg("--session").arg(s);
        }
        if let Some(s) = script {
            cmd.env("DEMI_FAKE_SCRIPT", s);
        }
        let mut child = cmd.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).split(b'\n') {
                let Ok(line) = line else { break };
                if tx
                    .send(serde_json::from_slice(&line).expect("fake prints JSON"))
                    .is_err()
                {
                    break;
                }
            }
        });
        Fake {
            stdin: child.stdin.take(),
            child,
            rx,
            codec: PiCodec::new(AgentId::from("f"), 1, "s", "/repo"),
            seen: Vec::new(),
            usages: Vec::new(),
            _home: home,
        }
    }

    fn send(&mut self, v: Value) {
        let w = self.stdin.as_mut().unwrap();
        w.write_all(format!("{v}\n").as_bytes()).unwrap();
        w.flush().unwrap();
    }

    fn take(&mut self, timeout: Duration) -> Result<Value, RecvTimeoutError> {
        let v = self.rx.recv_timeout(timeout)?;
        for d in self.codec.decode(v.to_string().as_bytes(), Timestamp(0)) {
            match d {
                Decoded::Event(AgentEvent::Raw(_)) => panic!("codec fell back to Raw for {v}"),
                Decoded::Event(AgentEvent::Usage(usage)) => self.usages.push(usage),
                Decoded::Settled(settlement) => self.usages.extend(settlement.usage),
                _ => {}
            }
        }
        self.seen.push(v.clone());
        Ok(v)
    }

    /// Reads records until one matches, returning it.
    fn until(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.take(left) {
                Ok(v) if pred(&v) => return v,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for {what}; saw {:#?}", self.seen),
            }
        }
    }

    fn response(&mut self, id: &str) -> Value {
        self.until(id, |v| v["type"] == "response" && v["id"] == id)
    }

    fn settled(&mut self) -> Value {
        self.until("agent_settled", |v| v["type"] == "agent_settled")
    }

    /// Asserts nothing matching arrives within `ms`.
    fn quiet(&mut self, ms: u64, pred: impl Fn(&Value) -> bool) {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Ok(v) = self.take(end.saturating_duration_since(Instant::now())) {
            assert!(!pred(&v), "unexpected {v}");
        }
    }

    fn user_texts(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|v| v["type"] == "message_end" && v["message"]["role"] == "user")
            .map(|v| {
                v["message"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    fn assistant_texts(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|v| v["type"] == "message_end" && v["message"]["role"] == "assistant")
            .filter_map(|v| v["message"]["content"][0]["text"].as_str())
            .map(str::to_owned)
            .collect()
    }

    fn close(mut self) -> i32 {
        drop(self.stdin.take());
        self.child.wait().unwrap().code().unwrap()
    }
}

fn prompt(id: &str, text: &str) -> Value {
    json!({"id": id, "type": "prompt", "message": text})
}

fn set_model(f: &mut Fake, provider: &str, model: &str, window: u64) {
    f.send(json!({"id":"model", "type":"set_model", "provider":provider, "modelId":model}));
    let selected = f.response("model")["data"].clone();
    assert_eq!(selected["provider"], provider);
    assert_eq!(selected["id"], model);
    assert_eq!(selected["contextWindow"], window);
}

/// Check both the wire messages and the usage Demi actually decodes from them.
fn assert_model_usage(
    f: &mut Fake,
    from: (usize, usize),
    provider: &str,
    model: &str,
    window: u64,
) {
    let messages: Vec<_> = f.seen[from.0..]
        .iter()
        .filter(|v| {
            matches!(v["type"].as_str(), Some("message_start" | "message_end"))
                && v["message"]["role"] == "assistant"
        })
        .collect();
    assert!(
        messages.len() >= 2,
        "assistant starts and ends: {messages:?}"
    );
    for v in messages {
        assert_eq!(v["message"]["provider"], provider, "{v}");
        assert_eq!(v["message"]["model"], model, "{v}");
    }
    assert_stats_usage(f, provider, model, window);
    let usages = &f.usages[from.1..];
    assert!(usages.len() >= 2, "settlement and stats usage: {usages:?}");
    let key = format!("{provider}/{model}");
    for usage in usages {
        assert_eq!(usage.model.as_deref(), Some(key.as_str()), "{usage:?}");
    }
}

fn assert_stats_usage(f: &mut Fake, provider: &str, model: &str, window: u64) {
    f.send(json!({"id":"usage", "type":"get_session_stats"}));
    let stats = f.response("usage")["data"].clone();
    assert_eq!(stats["contextUsage"]["contextWindow"], window);
    let tokens = stats["tokens"]["total"].as_u64().unwrap();
    assert_eq!(stats["contextUsage"]["tokens"], tokens);
    let expected_percent = tokens as f64 / (window as f64 / 100.0);
    assert!((stats["contextUsage"]["percent"].as_f64().unwrap() - expected_percent).abs() < 1e-10);
    let usage = f.usages.last().unwrap();
    assert_eq!(
        usage.model.as_deref(),
        Some(format!("{provider}/{model}").as_str())
    );
    let context = usage.context.unwrap();
    assert_eq!(context.window, window);
    assert_eq!(context.used, Some(tokens));
    assert!((context.percent.unwrap() - expected_percent as f32).abs() < 1e-6);
}

fn assistant_models(f: &Fake) -> Vec<&str> {
    f.seen
        .iter()
        .filter(|v| {
            matches!(v["type"].as_str(), Some("message_start" | "message_end"))
                && v["message"]["role"] == "assistant"
        })
        .map(|v| {
            assert_eq!(v["message"]["provider"], "fake", "{v}");
            v["message"]["model"].as_str().unwrap()
        })
        .collect()
}

/// Removing the duplicate message vector must retain its append-order view,
/// including abandoned branches, and exclude compaction/custom entries.
fn assert_message_views(f: &mut Fake) -> Vec<Value> {
    f.send(json!({"id":"entries-view", "type":"get_entries"}));
    let entries = f.response("entries-view")["data"]["entries"].clone();
    let messages: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "message")
        .map(|e| e["message"].clone())
        .collect();
    f.send(json!({"id":"messages-view", "type":"get_messages"}));
    assert_eq!(
        f.response("messages-view")["data"]["messages"],
        json!(messages)
    );
    f.send(json!({"id":"state-view", "type":"get_state"}));
    assert_eq!(
        f.response("state-view")["data"]["messageCount"],
        messages.len()
    );
    f.send(json!({"id":"stats-view", "type":"get_session_stats"}));
    let stats = f.response("stats-view")["data"].clone();
    assert_eq!(stats["totalMessages"], messages.len());
    assert_eq!(
        stats["userMessages"],
        messages.iter().filter(|m| m["role"] == "user").count()
    );
    assert_eq!(
        stats["assistantMessages"],
        messages.iter().filter(|m| m["role"] == "assistant").count()
    );
    messages
}

#[test]
fn model_changes_update_tool_reply_error_and_decoded_usage_with_catalog_windows() {
    let mut f = Fake::start(None, None);
    f.send(json!({"id":"catalog", "type":"get_available_models"}));
    let models = f.response("catalog")["data"]["models"].clone();
    assert_eq!(models[0]["contextWindow"], 100_000);
    assert_eq!(models[1]["contextWindow"], 200_000);

    // Switch in both directions and keep the fake's permissive custom-model
    // behaviour, without applying fake-2's window to another provider.
    for (provider, model, window) in [
        ("fake", "fake-2", 200_000),
        ("fake", "fake-1", 100_000),
        ("custom", "fake-2", 100_000),
    ] {
        set_model(&mut f, provider, model, window);
        for error in [None, Some("scripted failure")] {
            let from = (f.seen.len(), f.usages.len());
            let mut turn = json!({"reply":"answer", "thinking":"thought", "tools":[
                {"name":"bash", "args":{"command":"echo ok"}, "result":"ok"},
                {"name":"read", "args":{"path":"file"}, "result":"contents", "is_error":true}
            ]});
            if let Some(error) = error {
                turn["error"] = json!(error);
            }
            f.send(prompt("p", &format!("fake:{turn}")));
            assert_eq!(f.response("p")["data"]["disposition"], "started");
            assert_eq!(f.settled()["aborted"], false);
            assert_model_usage(&mut f, from, provider, model, window);
        }
    }
    assert_eq!(f.close(), 0);
}

#[test]
fn reopened_script_offset_and_tool_ids_count_messages_not_compaction_entries() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("session.jsonl");
    let script = dir.path().join("script.jsonl");
    std::fs::write(
        &script,
        format!(
            "{}\n{}\n",
            json!({"reply":"first"}),
            json!({
                "reply":"second", "tools":[
                    {"name":"bash", "args":{}, "result":"one"},
                    {"name":"read", "args":{}, "result":"two"}
                ]
            })
        ),
    )
    .unwrap();
    let mut f = Fake::start(Some(&session), Some(&script));
    f.send(prompt("p", "first prompt"));
    f.settled();
    f.send(json!({"id":"compact", "type":"compact"}));
    f.response("compact");
    assert_eq!(assert_message_views(&mut f).len(), 2);
    assert_eq!(f.close(), 0);

    let mut reopened = Fake::start(Some(&session), Some(&script));
    assert_eq!(assert_message_views(&mut reopened).len(), 2);
    reopened.send(prompt("p", "second prompt"));
    reopened.settled();
    assert_eq!(reopened.assistant_texts(), ["second"]);
    let messages = assert_message_views(&mut reopened);
    assert_eq!(
        messages.len(),
        8,
        "two users, four assistants, two tool results"
    );
    assert_eq!(messages[3]["content"][0]["id"], "call_3_0");
    assert_eq!(messages[4]["toolCallId"], "call_3_0");
    assert_eq!(messages[5]["content"][0]["id"], "call_5_1");
    assert_eq!(messages[6]["toolCallId"], "call_5_1");
    assert_eq!(reopened.close(), 0);
}

#[test]
fn launch_model_sets_window_and_subsequent_set_model_replaces_it() {
    let mut f = Fake::start_with_args(None, None, &["--model", "fake/fake-2"]);
    f.send(prompt("p", "hello"));
    f.settled();
    assert_model_usage(&mut f, (0, 0), "fake", "fake-2", 200_000);
    set_model(&mut f, "fake", "fake-1", 100_000);
    let from = (f.seen.len(), f.usages.len());
    f.send(prompt("p", "again"));
    f.settled();
    assert_model_usage(&mut f, from, "fake", "fake-1", 100_000);
    assert_eq!(f.close(), 0);
}

#[test]
fn selected_model_survives_retry_failure_and_abort_in_backoff_or_stream() {
    for mode in ["failure", "backoff", "stream"] {
        let mut f = Fake::start(None, None);
        set_model(&mut f, "fake", "fake-2", 200_000);
        let from = (f.seen.len(), f.usages.len());
        let retry = json!({"retry":{
            "initial_error":"overloaded", "final_error":"still overloaded",
            "backoff_ms":if mode == "backoff" { 5000 } else { 0 },
            "stream_delay_ms":if mode == "stream" { 5000 } else { 0 }
        }});
        f.send(prompt("p", &format!("fake:{retry}")));
        f.response("p");
        if mode != "failure" {
            f.until("retry abort point", |v| {
                if mode == "backoff" {
                    v["type"] == "auto_retry_start"
                } else {
                    v["type"] == "message_update"
                }
            });
            f.send(json!({"id":"abort", "type":"abort"}));
        }
        assert_eq!(f.settled()["aborted"], mode != "failure");
        if mode != "failure" {
            assert_eq!(f.response("abort")["success"], true);
        }
        assert_model_usage(&mut f, from, "fake", "fake-2", 200_000);
        assert_eq!(f.close(), 0);
    }
}

#[test]
fn selected_model_survives_abort_during_text_or_tool() {
    for tool in [false, true] {
        let mut f = Fake::start(None, None);
        set_model(&mut f, "fake", "fake-2", 200_000);
        let from = (f.seen.len(), f.usages.len());
        let turn = if tool {
            json!({"tools":[{"name":"bash", "args":{}, "result":"done", "ms":5000}]})
        } else {
            json!({"reply":"partial", "chunks":7, "delay_ms":1000})
        };
        f.send(prompt("p", &format!("fake:{turn}")));
        f.until("abort point", |v| {
            if tool {
                v["type"] == "tool_execution_start"
            } else {
                v["type"] == "message_update"
            }
        });
        f.send(json!({"id":"abort", "type":"abort"}));
        assert_eq!(f.settled()["aborted"], true);
        f.response("abort");
        assert_model_usage(&mut f, from, "fake", "fake-2", 200_000);
        assert_eq!(f.close(), 0);
    }
}

#[test]
fn model_switch_during_streaming_then_abort_keeps_the_open_message_model() {
    let mut f = Fake::start(None, None);
    // Observe a streamed delta, then interrupt the long pause before text:
    // no sleep or race against completion is needed to place the model switch.
    let turn = json!({"thinking":"in flight", "reply":"pending", "chunks":7, "delay_ms":60_000});
    f.send(prompt("p", &format!("fake:{turn}")));
    f.until("streamed thinking delta", |v| {
        v["type"] == "message_update" && v["assistantMessageEvent"]["type"] == "thinking_delta"
    });
    set_model(&mut f, "fake", "fake-2", 200_000);
    f.send(json!({"id":"abort", "type":"abort"}));
    let end = f.until("aborted assistant", |v| {
        v["type"] == "message_end" && v["message"]["role"] == "assistant"
    });
    assert_eq!(end["message"]["errorMessage"], "This operation was aborted");
    assert_eq!(f.settled()["aborted"], true);
    f.response("abort");
    assert_eq!(assistant_models(&f), ["fake-1", "fake-1"]);
    assert_eq!(
        f.usages.last().unwrap().model.as_deref(),
        Some("fake/fake-1")
    );

    let from = (f.seen.len(), f.usages.len());
    f.send(prompt("next", "after abort"));
    f.settled();
    assert_model_usage(&mut f, from, "fake", "fake-2", 200_000);
    assert_eq!(f.close(), 0);
}

#[test]
fn model_switch_during_retry_backoff_applies_to_the_next_attempt() {
    let mut f = Fake::start_with_args(None, None, &["--model", "fake/fake-2"]);
    let turn = json!({"retry":{
        "initial_error":"overloaded", "final_error":"still overloaded", "backoff_ms":5000
    }});
    f.send(prompt("p", &format!("fake:{turn}")));
    f.until("retry backoff", |v| v["type"] == "auto_retry_start");
    // The failed attempt has ended. Change selection during its scripted
    // backoff and check the response precedes the next assistant start.
    set_model(&mut f, "fake", "fake-1", 100_000);
    assert_eq!(assistant_models(&f), ["fake-2", "fake-2"]);
    let next = f.until("retry assistant start", |v| {
        v["type"] == "message_start" && v["message"]["role"] == "assistant"
    });
    assert_eq!(next["message"]["model"], "fake-1");
    assert_eq!(f.settled()["aborted"], false);
    assert_eq!(
        assistant_models(&f),
        ["fake-2", "fake-2", "fake-1", "fake-1"]
    );
    assert_stats_usage(&mut f, "fake", "fake-1", 100_000);
    assert_eq!(f.close(), 0);
}

#[test]
fn model_switch_during_tool_execution_applies_to_the_following_reply() {
    let mut f = Fake::start(None, None);
    // A dialog is a deterministic barrier: the tool cannot finish until the
    // test releases it, regardless of how long set_model takes.
    let turn = json!({"reply":"after tool", "tools":[{
        "name":"bash", "args":{}, "ask":{"method":"input", "title":"tool barrier"}
    }]});
    f.send(prompt("p", &format!("fake:{turn}")));
    let dialog = f.until("tool barrier", |v| v["type"] == "extension_ui_request");
    assert_eq!(assistant_models(&f), ["fake-1", "fake-1"]);
    set_model(&mut f, "fake", "fake-2", 200_000);
    f.send(json!({"type":"extension_ui_response", "id":dialog["id"], "value":"continue"}));
    assert_eq!(f.settled()["aborted"], false);
    assert_eq!(
        assistant_models(&f),
        ["fake-1", "fake-1", "fake-2", "fake-2"]
    );
    assert_eq!(f.assistant_texts(), ["after tool"]);
    assert_stats_usage(&mut f, "fake", "fake-2", 200_000);
    assert_eq!(f.close(), 0);
}

#[test]
fn reply_envelopes_keep_optional_ids_data_and_errors() {
    let mut f = Fake::start(None, None);
    for id in [
        None,
        Some(json!("request")),
        Some(json!(7)),
        Some(Value::Null),
    ] {
        for (command, success, data, error) in [
            ("abort", true, None, None),
            ("get_messages", true, Some(json!({"messages":[]})), None),
            ("unknown", false, None, Some("Unknown command: unknown")),
        ] {
            let mut request = json!({"type":command});
            let mut expected = json!({"type":"response", "command":command, "success":success});
            if let Some(id) = &id {
                request["id"] = id.clone();
                if !id.is_null() {
                    expected["id"] = id.clone();
                }
            }
            if let Some(data) = data {
                expected["data"] = data;
            }
            if let Some(error) = error {
                expected["error"] = json!(error);
            }
            f.send(request);
            assert_eq!(
                f.until("reply envelope", |v| v["type"] == "response"),
                expected
            );
        }
    }
    f.stdin.as_mut().unwrap().write_all(b"{not json\n").unwrap();
    assert_eq!(
        f.until("parse reply", |v| v["type"] == "response"),
        json!({
            "type":"response", "command":"parse", "success":false, "error":"Failed to parse command"
        })
    );
    assert_eq!(f.close(), 0);
}

#[test]
fn idle_prompt_runs_and_writes_the_session_file_lazily() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("sessions/a.jsonl");
    let mut f = Fake::start(Some(&session), None);
    f.send(json!({"id": "s", "type": "get_state"}));
    let st = f.response("s");
    assert_eq!(
        (
            st["data"]["isStreaming"].as_bool(),
            st["data"]["messageCount"].as_u64()
        ),
        (Some(false), Some(0))
    );
    assert!(!session.exists(), "no session file before the first prompt");

    f.send(prompt("p", "hello"));
    assert_eq!(f.response("p")["data"]["disposition"], "started");
    assert_eq!(f.settled()["aborted"], false);
    let reply = f
        .seen
        .iter()
        .find(|v| v["type"] == "message_update")
        .unwrap();
    assert_eq!(reply["assistantMessageEvent"]["delta"], "ok: hello");
    let file = std::fs::read_to_string(&session).unwrap();
    assert_eq!(file.lines().count(), 3, "header, user, assistant: {file}");

    f.send(json!({"id": "m", "type": "get_messages"}));
    assert_eq!(
        f.response("m")["data"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    f.send(json!({"id": "x", "type": "get_session_stats"}));
    let stats = f.response("x");
    assert!(stats["data"]["tokens"]["input"].as_u64().unwrap() > 0);
    assert_eq!(f.close(), 0);
}

#[test]
fn busy_prompt_needs_streaming_behavior_and_queues_by_kind() {
    let mut f = Fake::start(None, None);
    f.send(prompt(
        "p",
        r#"fake:{"reply": "slow reply", "chunks": 5, "delay_ms": 60}"#,
    ));
    f.response("p");
    f.send(prompt("busy", "nope"));
    let busy = f.response("busy");
    assert_eq!(busy["success"], false);
    assert!(
        busy["error"]
            .as_str()
            .unwrap()
            .contains("streamingBehavior")
    );

    f.send(
        json!({"id": "fu", "type": "prompt", "message": "after", "streamingBehavior": "followUp"}),
    );
    f.send(
        json!({"id": "st", "type": "prompt", "message": "steer me", "streamingBehavior": "steer"}),
    );
    assert_eq!(f.response("fu")["data"]["disposition"], "queued");
    assert_eq!(f.response("st")["data"]["disposition"], "queued");
    f.settled();
    // Steering runs before follow-ups, all inside the one run.
    assert_eq!(f.user_texts()[1..], ["steer me", "after"]);
    assert_eq!(
        f.seen.iter().filter(|v| v["type"] == "agent_start").count(),
        1
    );
    f.close();
}

#[test]
fn idle_steer_only_queues_until_the_next_prompt() {
    let mut f = Fake::start(None, None);
    f.send(json!({"id": "s", "type": "steer", "message": "queued steer"}));
    assert_eq!(f.response("s")["data"]["disposition"], "queued");
    f.quiet(300, |v| v["type"] == "agent_start");
    f.send(prompt("p", "go"));
    f.settled();
    assert_eq!(f.user_texts(), ["go", "queued steer"]);
    // Both reach the model at once: one turn, one reply, to the steer (S3).
    assert_eq!(f.assistant_texts(), ["ok: queued steer"]);
    f.close();
}

#[test]
fn abort_ends_the_run_and_leaves_follow_ups_queued() {
    let mut f = Fake::start(None, None);
    f.send(prompt(
        "p",
        r#"fake:{"reply": "a long answer", "chunks": 20, "delay_ms": 100}"#,
    ));
    f.response("p");
    f.send(json!({"id": "fu", "type": "follow_up", "message": "later"}));
    f.until("first delta", |v| v["type"] == "message_update");
    f.send(json!({"id": "a", "type": "abort"}));
    let end = f.until("aborted message", |v| {
        v["type"] == "message_end" && v["message"]["role"] == "assistant"
    });
    assert_eq!(end["message"]["stopReason"], "error");
    assert_eq!(end["message"]["errorMessage"], "This operation was aborted");
    // The partial text streamed before the abort is kept.
    assert!(
        !end["message"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.settled()["aborted"], true);
    // Pi answers abort only once the session is idle.
    f.response("a");
    assert_eq!(f.user_texts().len(), 1, "the queued follow-up did not run");

    f.send(json!({"id": "c", "type": "clear_queue"}));
    let cleared = f.response("c");
    assert_eq!(
        cleared["data"],
        json!({"steering": [], "followUp": ["later"]})
    );
    f.close();
}

#[test]
fn manual_compaction_aborts_running_turn_before_compacting() {
    let mut f = Fake::start(None, None);
    f.send(prompt(
        "p",
        r#"fake:{"reply": "a long answer", "chunks": 40, "delay_ms": 100}"#,
    ));
    f.response("p");
    f.until("first delta", |v| {
        v["type"] == "message_update" && v["assistantMessageEvent"]["type"] == "text_delta"
    });
    f.send(json!({"id": "fu", "type": "follow_up", "message": "later"}));
    assert_eq!(f.response("fu")["data"]["disposition"], "queued");

    f.send(json!({"id": "c", "type": "compact"}));
    f.until("manual compaction", |v| v["type"] == "compaction_end");
    let settled = f
        .seen
        .iter()
        .position(|v| v["type"] == "agent_settled")
        .expect("aborted turn settled");
    let compact_start = f
        .seen
        .iter()
        .position(|v| v["type"] == "compaction_start")
        .expect("manual compaction started");
    assert_eq!(f.seen[settled]["aborted"], true);
    assert!(
        settled < compact_start,
        "turn settles before compaction starts"
    );
    assert!(
        f.seen
            .iter()
            .any(|v| v["type"] == "message_end" && v["message"]["stopReason"] == "error")
    );
    assert_eq!(f.response("c")["success"], true);
    assert_eq!(f.user_texts().len(), 1, "queued follow-up remains pending");

    f.send(json!({"id": "state", "type": "get_state"}));
    assert_eq!(f.response("state")["data"]["pendingMessageCount"], 1);
    f.send(json!({"id": "clear", "type": "clear_queue"}));
    assert_eq!(f.response("clear")["data"]["followUp"], json!(["later"]));
    assert_eq!(f.close(), 0);
}

#[test]
fn dialogs_answer_and_abort_does_not_cancel_them() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script.jsonl");
    let ask = |method: &str| json!({"tools": [{"name": "ask_user_question", "args": {}, "ask": {"method": method, "title": "Which?", "options": ["red", "blue"]}}], "reply": "done"});
    std::fs::write(&script, format!("{}\n{}\n", ask("select"), ask("input"))).unwrap();
    let mut f = Fake::start(None, Some(&script));

    f.send(prompt("p1", "first"));
    let req = f.until("dialog", |v| v["type"] == "extension_ui_request");
    assert_eq!(req["options"], json!(["red", "blue"]));
    f.send(json!({"type": "extension_ui_response", "id": "ui-unknown", "value": "x"}));
    f.send(json!({"type": "extension_ui_response", "id": req["id"], "value": "blue"}));
    let end = f.until("tool end", |v| v["type"] == "tool_execution_end");
    assert_eq!(end["result"]["content"][0]["text"], "answer: blue");
    f.settled();

    // Abort while the dialog is open: the tool stays blocked until cancelled.
    f.send(prompt("p2", "second"));
    let req = f.until("dialog", |v| v["type"] == "extension_ui_request");
    assert_eq!(req["method"], "input");
    f.send(json!({"id": "a", "type": "abort"}));
    f.send(json!({"id": "s", "type": "get_state"}));
    assert_eq!(f.response("s")["data"]["isStreaming"], true);
    f.quiet(200, |v| v["type"] == "agent_settled" || v["id"] == "a");
    f.send(json!({"type": "extension_ui_response", "id": req["id"], "cancelled": true}));
    let end = f.until("tool end", |v| v["type"] == "tool_execution_end");
    assert_eq!(end["isError"], true);
    assert_eq!(f.settled()["aborted"], true);
    f.response("a");
    f.close();
}

#[test]
fn dialog_timeout_compaction_and_unknown_commands() {
    let mut f = Fake::start(None, None);
    let turn = json!({"tools": [{"name": "ask", "ask": {"method": "confirm", "title": "Sure?", "timeout": 100}}]});
    f.send(prompt("p", &format!("fake:{turn}")));
    let req = f.until("dialog", |v| v["type"] == "extension_ui_request");
    assert_eq!(req["timeout"], 100);
    let end = f.until("tool end", |v| v["type"] == "tool_execution_end");
    assert_eq!(end["result"]["content"][0]["text"], "timed out");
    f.settled();

    f.send(json!({"id": "c", "type": "compact"}));
    f.until("compaction", |v| v["type"] == "compaction_end");
    // The response carries the result, so it follows compaction_end.
    let kept = f.response("c")["data"]["firstKeptEntryId"].clone();
    f.send(json!({"id":"entries", "type":"get_entries"}));
    let entries = f.response("entries")["data"]["entries"].clone();
    assert!(entries.as_array().unwrap().iter().any(|e| e["id"] == kept));

    f.send(json!({"id": "u", "type": "frobnicate"}));
    assert_eq!(f.response("u")["success"], false);
    f.stdin.as_mut().unwrap().write_all(b"{not json\n").unwrap();
    f.until("parse error", |v| {
        v["command"] == "parse" && v["success"] == false
    });
    f.send(prompt("bad", "fake:{not a turn"));
    let end = f.until("error", |v| {
        v["type"] == "message_end" && v["message"]["stopReason"] == "error"
    });
    assert!(
        end["message"]["errorMessage"]
            .as_str()
            .unwrap()
            .starts_with("bad fake directive")
    );
    f.settled();
    assert_eq!(f.close(), 0);
}

#[test]
fn control_rpc_shapes_and_prompt_dispositions_match_pi() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("session.jsonl");
    let mut f = Fake::start(Some(&session), None);

    f.send(json!({"id":"commands","type":"get_commands"}));
    let commands = f.response("commands")["data"]["commands"].clone();
    assert_eq!(commands[0]["name"], "review:1");
    assert_eq!(commands[1]["name"], "review:2");
    assert_eq!(commands[2]["source"], "skill");
    assert_eq!(commands[3]["source"], "prompt");
    assert_eq!(commands[6]["description"], "Uses ui.custom()");

    f.send(json!({"id":"models","type":"get_available_models"}));
    assert_eq!(
        f.response("models")["data"]["models"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    f.send(json!({"id":"levels","type":"get_available_thinking_levels"}));
    assert_eq!(f.response("levels")["data"]["levels"][0], "off");
    f.send(json!({"id":"set-model","type":"set_model","provider":"fake","modelId":"fake-2"}));
    assert_eq!(f.response("set-model")["data"]["id"], "fake-2");
    f.send(json!({"id":"set-thinking","type":"set_thinking_level","level":"high"}));
    assert_eq!(f.response("set-thinking")["success"], true);
    f.send(json!({"id":"state","type":"get_state"}));
    let state = f.response("state")["data"].clone();
    assert_eq!(state["model"]["id"], "fake-2");
    assert_eq!(state["thinkingLevel"], "high");

    f.send(json!({"id":"name","type":"set_session_name","name":"named"}));
    f.response("name");
    f.send(json!({"id":"state-name","type":"get_state"}));
    assert_eq!(f.response("state-name")["data"]["sessionName"], "named");
    f.send(json!({"id":"export","type":"export_html","outputPath":"/tmp/out.html"}));
    assert_eq!(f.response("export")["data"]["path"], "/tmp/out.html");

    f.send(prompt("handled", "/handled"));
    assert_eq!(f.response("handled")["data"]["disposition"], "handled");
    f.quiet(100, |v| v["type"] == "agent_start");
    f.send(prompt("independent", "/handled-run"));
    assert_eq!(f.response("independent")["data"]["disposition"], "handled");
    f.until("independent run", |v| v["type"] == "agent_start");
    f.settled();

    f.send(prompt("ordinary", "hello"));
    assert_eq!(f.response("ordinary")["data"]["disposition"], "started");
    f.settled();
    f.send(json!({"id":"last","type":"get_last_assistant_text"}));
    assert_eq!(f.response("last")["data"]["text"], "ok: hello");
    f.send(json!({"id":"stats","type":"get_session_stats"}));
    let stats = f.response("stats")["data"].clone();
    assert!(stats["tokens"]["total"].as_u64().unwrap() > 0);
    assert_eq!(f.close(), 0);
}

#[test]
fn prompt_refused_during_manual_compaction() {
    let mut f = Fake::start(None, None);
    f.send(json!({"id":"compact","type":"compact"}));
    f.until("compaction begins", |v| v["type"] == "compaction_start");
    f.send(prompt("during", "must stay in the Demi draft"));
    let refused = f.response("during");
    assert_eq!(refused["success"], false);
    assert!(refused["error"].as_str().unwrap().contains("compacting"));
    f.until("compaction ends", |v| v["type"] == "compaction_end");
    assert_eq!(f.response("compact")["success"], true);
    assert!(
        f.user_texts().is_empty(),
        "refused prompt never starts a run"
    );
    f.close();
}

#[test]
fn stdin_close_with_a_pending_dialog_exits_cleanly() {
    let mut f = Fake::start(None, None);
    let turn = json!({"tools": [{"name": "ask", "ask": {"method": "input", "title": "?"}}]});
    f.send(prompt("p", &format!("fake:{turn}")));
    f.until("dialog", |v| v["type"] == "extension_ui_request");
    assert_eq!(f.close(), 0);
}

#[test]
fn busy_steering_lands_after_the_tool_batch() {
    let mut f = Fake::start(None, None);
    let turn = json!({"tools": [{"name": "bash", "args": {"command": "sleep"}, "result": "done", "ms": 300}], "reply": "FIRST"});
    f.send(prompt("p", &format!("fake:{turn}")));
    f.until("tool start", |v| v["type"] == "tool_execution_start");
    // Any streamingBehavior other than followUp is treated as steer.
    f.send(
        json!({"id": "s", "type": "prompt", "message": "steered", "streamingBehavior": "bogus"}),
    );
    assert_eq!(f.response("s")["data"]["disposition"], "queued");
    f.settled();
    let texts: Vec<String> = f
        .seen
        .iter()
        .filter(|v| {
            v["type"] == "message_update" && v["assistantMessageEvent"]["type"] == "text_delta"
        })
        .map(|v| {
            v["assistantMessageEvent"]["delta"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert!(
        !texts.contains(&"FIRST".to_owned()),
        "the steer preempted the scripted reply: {texts:?}"
    );
    assert_eq!(f.user_texts()[1], "steered");
    f.close();
}
