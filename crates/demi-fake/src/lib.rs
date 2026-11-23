//! `demi-fake-pi`: a scripted stand-in for `pi --mode rpc` (M1 ticket 04).
//!
//! It reproduces the Pi RPC behaviour Demi depends on, as recorded in S3:
//! - `prompt` starts a run when idle; when busy it needs `streamingBehavior`
//!   (`steer` or `followUp`) and is otherwise rejected;
//! - `steer` / `follow_up` only queue, even when idle; these commands and
//!   `get_messages` are kept for Pi parity (Demi uses `prompt` / `get_entries`);
//! - `abort` ends the run (`stopReason: "error"`, then
//!   `agent_settled{aborted:true}`) but does not cancel an open dialog: the
//!   blocked tool waits for `extension_ui_response{cancelled:true}`; queued
//!   follow-ups stay queued;
//! - `compact` aborts an active run, waits for settlement, and then emits manual
//!   compaction events; queued follow-ups remain pending;
//! - `clear_queue` returns the cleared texts;
//! - the session file (`--session`) is written once the first user message
//!   completes;
//! - `get_entries{since?}` returns append-order entries plus the leaf; an
//!   unknown `since` fails, and reopening `--session` loads the saved entries;
//! - stdin EOF exits 0.
//!
//! Turns come from `$DEMI_FAKE_SCRIPT` (JSONL, one [`Turn`] per prompt), or
//! from a prompt of the form `fake:{...}`; otherwise the reply echoes the
//! prompt.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Notify, oneshot};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Turn {
    reply: Option<String>,
    thinking: Option<String>,
    tools: Vec<ToolStep>,
    /// Ends the turn with `stopReason: "error"`.
    error: Option<String>,
    /// The reply is streamed in this many deltas…
    chunks: Option<usize>,
    /// …with this delay before each one.
    delay_ms: u64,
    /// Delay between the `started` receipt and `agent_start` (Pi's
    /// `before_agent_start` handlers). An abort meanwhile still starts the
    /// run and settles it aborted, as Pi does.
    start_delay_ms: u64,
    /// Pads the run's `agent_end` to at least this many bytes.
    agent_end_bytes: usize,
    /// Emits an unknown record of at least this many bytes before the reply.
    blob_bytes: usize,
    /// Fire-and-forget extension UI calls (`setStatus`, `setWidget`), each
    /// emitted as an `extension_ui_request` before the reply.
    ui: Vec<Value>,
    /// Simulates Pi's auto-retry lifecycle, including aborts in backoff or a
    /// streamed retry. Used only by scripted tests.
    retry: Option<Retry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Retry {
    initial_error: String,
    final_error: String,
    backoff_ms: u64,
    stream_delay_ms: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ToolStep {
    name: String,
    args: Value,
    result: String,
    is_error: bool,
    ms: u64,
    /// A dialog opened while the tool runs (like `ask_user_question`).
    ask: Option<Ask>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Ask {
    method: String,
    title: String,
    options: Vec<String>,
    message: Option<String>,
    placeholder: Option<String>,
    prefill: Option<String>,
    timeout: Option<u64>,
}

#[derive(Default)]
struct State {
    streaming: bool,
    aborted: bool,
    /// `abort` replies wait until the run settles (Pi `rpc-commands.md`).
    abort_replies: Vec<Value>,
    /// Manual compaction first aborts an active run, then replies after compaction.
    compact_replies: Vec<Value>,
    compacting: bool,
    compact_delay_ms: u64,
    model_provider: String,
    model_id: String,
    thinking_level: String,
    session_name: Option<String>,
    last_assistant_text: Option<String>,
    steering: VecDeque<String>,
    follow_up: VecDeque<String>,
    dialogs: HashMap<String, oneshot::Sender<Value>>,
    /// The session's append-only entries, including messages on all branches.
    entries: Vec<Value>,
    leaf: Option<String>,
    script: VecDeque<Turn>,
    session_file: Option<PathBuf>,
    session_written: bool,
    next_id: u64,
    input_tokens: u64,
    output_tokens: u64,
    agent_end_bytes: usize,
}

impl State {
    /// Match the fake's append-order message view, not just the active branch.
    fn messages(&self) -> impl Iterator<Item = &Value> {
        self.entries
            .iter()
            .filter(|e| e["type"] == "message")
            .map(|e| &e["message"])
    }
}

type Shared = Rc<RefCell<State>>;

fn out(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn out_update(event: Value) {
    out(json!({"type": "message_update", "usage": usage(0, 0), "assistantMessageEvent": event}));
}

fn reply(id: &Value, command: &str, result: Result<Option<Value>, &str>) {
    let mut v = json!({"type": "response", "command": command, "success": result.is_ok()});
    if !id.is_null() {
        v["id"] = id.clone();
    }
    match result {
        Ok(Some(data)) => v["data"] = data,
        Ok(None) => {}
        Err(error) => v["error"] = json!(error),
    }
    out(v);
}

fn respond(id: &Value, command: &str, data: Option<Value>) {
    reply(id, command, Ok(data));
}

fn respond_commands(id: &Value) {
    respond(
        id,
        "get_commands",
        Some(json!({"commands": [
            {"name": "review:1", "description": "First review command", "source": "extension"},
            {"name": "review:2", "description": "Second review command", "source": "extension"},
            {"name": "skill:review", "source": "skill"},
            {"name": "fix-tests", "description": "Fix failing tests", "source": "prompt"},
            {"name": "handled", "description": "Handled extension command", "source": "extension"},
            {"name": "handled-run", "description": "Handled extension that starts independent work", "source": "extension"},
            {"name": "panel", "description": "Uses ui.custom()", "source": "extension"}
        ]})),
    );
}

fn fail(id: &Value, command: &str, error: &str) {
    reply(id, command, Err(error));
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn usage(input: u64, output: u64) -> Value {
    json!({"input": input, "output": output, "cacheRead": 0, "cacheWrite": 0, "totalTokens": input + output,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}})
}

/// Capture the selected model once per assistant message, before it streams.
fn assistant_shell(st: &State) -> Value {
    json!({"role": "assistant", "content": [], "provider": st.model_provider, "model": st.model_id})
}

fn queue_update(st: &State) {
    out(json!({"type": "queue_update", "steering": st.steering, "followUp": st.follow_up}));
}

fn append_session(st: &mut State, message: &Value) {
    append_entry(st, json!({"type":"message", "message":message}));
}

fn append_entry(st: &mut State, mut entry: Value) {
    let id = format!("e{}", st.entries.len() + 1);
    entry["id"] = json!(id);
    entry["parentId"] = json!(st.leaf);
    // Entry timestamps are ISO strings; nested message timestamps are Unix ms.
    entry["timestamp"] = json!("2026-01-01T00:00:00.000Z");
    st.leaf = Some(id);
    st.entries.push(entry.clone());
    let Some(path) = st.session_file.clone() else {
        return;
    };
    let mut lines = String::new();
    if !st.session_written {
        st.session_written = true;
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        lines.push_str(
            &json!({"type": "session", "version": 3, "id": "fake-session", "timestamp": "2026-01-01T00:00:00.000Z"})
                .to_string(),
        );
        lines.push('\n');
    }
    lines.push_str(&entry.to_string());
    lines.push('\n');
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path);
    if let Ok(mut f) = file {
        let _ = f.write_all(lines.as_bytes());
    }
}

/// Reopening selects the last persisted entry, as Pi's SessionManager does.
fn load_session(st: &mut State) {
    let text = st
        .session_file
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    st.session_written = !text.is_empty();
    st.entries = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["type"] != "session" && e["id"].is_string())
        .collect();
    st.leaf = st
        .entries
        .last()
        .and_then(|e| e["id"].as_str())
        .map(str::to_owned);
}

/// Sleeps unless the run is aborted first. Returns false when aborted.
async fn pause(st: &Shared, wake: &Notify, ms: u64) -> bool {
    if st.borrow().aborted {
        return false;
    }
    if ms > 0 {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
            _ = wake.notified() => {}
        }
    }
    !st.borrow().aborted
}

fn next_turn(st: &mut State, prompt: &str) -> Turn {
    // `fake-env:NAME` replies with the harness's own value of NAME, so tests
    // can check the environment Demi launched it with.
    if let Some(name) = prompt.strip_prefix("fake-env:") {
        let value = std::env::var(name.trim()).unwrap_or_else(|_| "<unset>".into());
        return Turn {
            reply: Some(format!("env {}={value}", name.trim())),
            ..Turn::default()
        };
    }
    if let Some(inline) = prompt.strip_prefix("fake:") {
        return serde_json::from_str(inline).unwrap_or_else(|e| Turn {
            error: Some(format!("bad fake directive: {e}")),
            ..Turn::default()
        });
    }
    st.script.pop_front().unwrap_or_else(|| Turn {
        reply: Some(format!("ok: {prompt}")),
        ..Turn::default()
    })
}

/// One run: the prompt, then queued steering, then queued follow-ups.
async fn run(st: Shared, wake: Rc<Notify>, prompt: String) {
    let start_delay = prompt
        .strip_prefix("fake:")
        .and_then(|inline| serde_json::from_str::<Turn>(inline).ok())
        .map_or(0, |t| t.start_delay_ms);
    pause(&st, &wake, start_delay).await;
    out(json!({"type": "agent_start"}));
    let mut input = Some(prompt);
    while let Some(text) = input.take() {
        if !turn(&st, &wake, &text).await {
            break;
        }
        let mut s = st.borrow_mut();
        input = s.steering.pop_front().or_else(|| s.follow_up.pop_front());
        if input.is_some() {
            queue_update(&s);
        }
    }
    let (aborted, replies, compactions) = {
        let mut s = st.borrow_mut();
        s.streaming = false;
        (
            std::mem::take(&mut s.aborted),
            std::mem::take(&mut s.abort_replies),
            std::mem::take(&mut s.compact_replies),
        )
    };
    let pad = std::mem::take(&mut st.borrow_mut().agent_end_bytes);
    if pad > 0 {
        // Pi's own field order (`type` first), which the size cap relies on.
        let text = "e".repeat(pad);
        let line = format!(
            r#"{{"type":"agent_end","messages":[{{"role":"user","content":"{text}"}}],"willRetry":false}}"#
        );
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{line}");
        let _ = o.flush();
    } else {
        out(json!({"type": "agent_end", "messages": [], "willRetry": false}));
    }
    out(json!({"type": "agent_settled", "aborted": aborted}));
    for id in compactions {
        finish_compaction(&st, &id).await;
    }
    for id in replies {
        respond(&id, "abort", None);
    }
}

async fn finish_compaction(st: &Shared, id: &Value) {
    st.borrow_mut().compacting = true;
    out(json!({"type": "compaction_start", "reason": "manual"}));
    let delay = st.borrow().compact_delay_ms;
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let first_kept = {
        let mut s = st.borrow_mut();
        s.compacting = false;
        let first_kept = s.leaf.clone();
        append_entry(
            &mut s,
            json!({"type":"compaction", "summary":"fake summary", "firstKeptEntryId":first_kept, "tokensBefore":10}),
        );
        first_kept
    };
    let result = json!({"summary": "fake summary", "firstKeptEntryId": first_kept, "tokensBefore": 10,
        "estimatedTokensAfter": 2, "details": {}});
    out(
        json!({"type": "compaction_end", "reason": "manual", "aborted": false, "willRetry": false,
        "result": result}),
    );
    respond(id, "compact", Some(result));
}

fn user_message(s: &mut State, text: &str) {
    let user =
        json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": now_ms()});
    out(json!({"type": "message_start", "message": user}));
    out(json!({"type": "message_end", "message": user}));
    s.input_tokens += text.len() as u64;
    append_session(s, &user);
}

/// Runs one scripted turn. Returns false when the run must stop.
async fn turn(st: &Shared, wake: &Notify, prompt: &str) -> bool {
    out(json!({"type": "turn_start"}));
    let script = {
        let mut s = st.borrow_mut();
        user_message(&mut s, prompt);
        // Steers already queued reach the model together with this message
        // (S3: an idle steer and the next prompt got one reply, to the steer).
        let mut last = prompt.to_owned();
        if !s.steering.is_empty() {
            let steers: Vec<String> = s.steering.drain(..).collect();
            queue_update(&s);
            for text in steers {
                user_message(&mut s, &text);
                last = text;
            }
        }
        let t = next_turn(&mut s, &last);
        s.agent_end_bytes = s.agent_end_bytes.max(t.agent_end_bytes);
        t
    };
    for (i, call) in script.ui.iter().enumerate() {
        let mut request = json!({"type": "extension_ui_request", "id": format!("fake-ui-{i}")});
        if let (Some(request), Some(call)) = (request.as_object_mut(), call.as_object()) {
            request.extend(call.clone());
        }
        out(request);
    }
    if script.blob_bytes > 0 {
        out(json!({"type": "fake_blob", "data": "z".repeat(script.blob_bytes)}));
    }
    if let Some(retry) = &script.retry {
        return retry_turn(st, wake, retry).await;
    }

    // Tool calls first, each in its own assistant message.
    for (i, tool) in script.tools.iter().enumerate() {
        let id = format!("call_{}_{}", st.borrow().messages().count(), i);
        let call = json!({"type": "toolCall", "id": id, "name": tool.name, "arguments": tool.args});
        let mut assistant = assistant_shell(&st.borrow());
        out(json!({"type": "message_start", "message": assistant}));
        assistant["content"] = json!([call]);
        assistant["stopReason"] = json!("toolUse");
        assistant["usage"] = usage(0, 0);
        out_update(
            json!({"type": "toolcall_start", "contentIndex": 0, "id": id, "toolName": tool.name}),
        );
        out_update(json!({"type": "toolcall_end", "contentIndex": 0, "toolCall": call}));
        out(json!({"type": "message_end", "message": assistant}));
        append_session(&mut st.borrow_mut(), &assistant);
        out(
            json!({"type": "tool_execution_start", "toolCallId": id, "toolName": tool.name, "args": tool.args}),
        );

        let mut result = tool.result.clone();
        if let Some(ask) = &tool.ask {
            result = dialog(st, ask).await;
        }
        let finished = pause(st, wake, tool.ms).await;
        let is_error = tool.is_error || !finished;
        if !finished {
            result = "aborted".into();
        }
        let res = json!({"content": [{"type": "text", "text": result}], "details": {}});
        out(
            json!({"type": "tool_execution_end", "toolCallId": id, "toolName": tool.name, "result": res, "isError": is_error}),
        );
        let tool_msg = json!({"role": "toolResult", "toolCallId": id, "toolName": tool.name, "content": res["content"], "isError": is_error});
        append_session(&mut st.borrow_mut(), &tool_msg);
        if !finished || st.borrow().aborted {
            return end_aborted(st, None);
        }
    }
    // Pi delivers steering after the current tool batch, before the model
    // answers; the run loop takes it as the next input.
    if !script.tools.is_empty() && !st.borrow().steering.is_empty() {
        out(
            json!({"type": "turn_end", "message": {"role": "assistant", "content": []}, "toolResults": []}),
        );
        return true;
    }

    let mut assistant = assistant_shell(&st.borrow());
    out(json!({"type": "message_start", "message": assistant}));
    if let Some(t) = &script.thinking {
        out_update(json!({"type": "thinking_delta", "contentIndex": 0, "delta": t}));
    }
    let reply = script.reply.clone().unwrap_or_default();
    let chunks = script.chunks.unwrap_or(1).max(1);
    let chars: Vec<char> = reply.chars().collect();
    let size = chars.len().div_ceil(chunks).max(1);
    let mut sent = String::new();
    for part in chars.chunks(size) {
        if !pause(st, wake, script.delay_ms).await {
            if !sent.is_empty() {
                assistant["content"] = json!([{"type": "text", "text": sent}]);
            }
            return end_aborted(st, Some(assistant));
        }
        let delta: String = part.iter().collect();
        sent.push_str(&delta);
        out_update(json!({"type": "text_delta", "contentIndex": 0, "delta": delta}));
    }
    let mut s = st.borrow_mut();
    s.output_tokens += reply.len() as u64;
    s.last_assistant_text = Some(reply.clone());
    assistant["content"] = json!([{"type": "text", "text": reply}]);
    assistant["stopReason"] = json!("stop");
    assistant["usage"] = usage(prompt.len() as u64, reply.len() as u64);
    if let Some(e) = &script.error {
        assistant["stopReason"] = json!("error");
        assistant["errorMessage"] = json!(e);
    }
    if let Some(thinking) = &script.thinking {
        assistant["content"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"type":"thinking","thinking":thinking}));
    }
    out(json!({"type": "message_end", "message": assistant}));
    out(json!({"type": "turn_end", "message": assistant, "toolResults": []}));
    append_session(&mut s, &assistant);
    script.error.is_none()
}

/// Models Pi 1.4's retry events sufficiently for codec and daemon tests.
async fn retry_turn(st: &Shared, wake: &Notify, retry: &Retry) -> bool {
    let initial = assistant_shell(&st.borrow());
    out(json!({"type": "message_start", "message": initial}));
    let initial = assistant_error(initial, &retry.initial_error, "error");
    out(json!({"type": "message_end", "message": initial}));
    append_session(&mut st.borrow_mut(), &initial);
    out(json!({"type": "agent_end", "messages": [], "willRetry": true}));
    out(
        json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 2, "delayMs": retry.backoff_ms, "errorMessage": retry.initial_error}),
    );

    if retry.backoff_ms > 0 && !pause(st, wake, retry.backoff_ms).await {
        out(
            json!({"type": "auto_retry_end", "success": false, "attempt": 2, "finalError": "Retry cancelled"}),
        );
        return false;
    }

    out(json!({"type": "agent_start"}));
    let assistant = assistant_shell(&st.borrow());
    out(json!({"type": "message_start", "message": assistant}));
    out(
        json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "retrying"}}),
    );
    if retry.stream_delay_ms > 0 && !pause(st, wake, retry.stream_delay_ms).await {
        let aborted = assistant_error(assistant, &retry.final_error, "aborted");
        out(json!({"type": "message_end", "message": aborted}));
        append_session(&mut st.borrow_mut(), &aborted);
        out(json!({"type": "auto_retry_end", "success": true, "attempt": 2}));
        return false;
    }

    let failed = assistant_error(assistant, &retry.final_error, "error");
    out(json!({"type": "message_end", "message": failed}));
    append_session(&mut st.borrow_mut(), &failed);
    out(json!({"type": "agent_end", "messages": [], "willRetry": false}));
    out(
        json!({"type": "auto_retry_end", "success": false, "attempt": 2, "finalError": retry.final_error}),
    );
    false
}

fn assistant_error(mut assistant: Value, error: &str, stop_reason: &str) -> Value {
    assistant["stopReason"] = json!(stop_reason);
    assistant["errorMessage"] = json!(error);
    assistant["usage"] = usage(0, 0);
    assistant
}

/// Ends an aborted turn, retaining an open message's model and partial text.
/// `None` means no assistant message is open yet.
fn end_aborted(st: &Shared, assistant: Option<Value>) -> bool {
    let assistant = assistant.unwrap_or_else(|| {
        let shell = assistant_shell(&st.borrow());
        out(json!({"type": "message_start", "message": shell}));
        shell
    });
    let assistant = assistant_error(assistant, "This operation was aborted", "error");
    out(json!({"type": "message_end", "message": assistant}));
    out(json!({"type": "turn_end", "message": assistant, "toolResults": []}));
    append_session(&mut st.borrow_mut(), &assistant);
    false
}

/// Opens a dialog and waits for its response. `abort` does not cancel it.
async fn dialog(st: &Shared, ask: &Ask) -> String {
    let (tx, rx) = oneshot::channel();
    let id = {
        let mut s = st.borrow_mut();
        s.next_id += 1;
        let id = format!("ui-{}", s.next_id);
        s.dialogs.insert(id.clone(), tx);
        id
    };
    let mut req =
        json!({"type": "extension_ui_request", "id": id, "method": ask.method, "title": ask.title});
    match ask.method.as_str() {
        "select" => req["options"] = json!(ask.options),
        "confirm" => req["message"] = json!(ask.message.clone().unwrap_or_default()),
        "input" => req["placeholder"] = json!(ask.placeholder.clone().unwrap_or_default()),
        "editor" => req["prefill"] = json!(ask.prefill.clone().unwrap_or_default()),
        _ => {}
    }
    if let Some(t) = ask.timeout {
        req["timeout"] = json!(t);
    }
    out(req);
    let answer = match ask.timeout {
        Some(t) => tokio::time::timeout(Duration::from_millis(t), rx)
            .await
            .ok()
            .and_then(Result::ok),
        None => rx.await.ok(),
    };
    st.borrow_mut().dialogs.remove(&id);
    match answer {
        None => "timed out".into(),
        Some(v) if v["cancelled"] == true => "cancelled".into(),
        Some(v) if v.get("confirmed").is_some() => format!("confirmed: {}", v["confirmed"]),
        Some(v) => format!("answer: {}", v["value"].as_str().unwrap_or_default()),
    }
}

fn context_window(provider: &str, id: &str) -> u64 {
    match (provider, id) {
        ("fake", "fake-2") => 200_000,
        // Keep accepting arbitrary model names for scripted launch/config tests.
        _ => 100_000,
    }
}

fn model_object(provider: &str, id: &str) -> Value {
    json!({"provider": provider, "id": id, "name": format!("Fake Model {id}"),
        "reasoning": true, "contextWindow": context_window(provider, id), "maxTokens": 8192})
}

fn stats(st: &State) -> Value {
    let total = st.input_tokens + st.output_tokens;
    let window = context_window(&st.model_provider, &st.model_id);
    json!({
        "sessionFile": st.session_file, "sessionId": "fake-session",
        "userMessages": st.messages().filter(|m| m["role"] == "user").count(),
        "assistantMessages": st.messages().filter(|m| m["role"] == "assistant").count(),
        "totalMessages": st.messages().count(),
        "tokens": {"input": st.input_tokens, "output": st.output_tokens, "cacheRead": 0, "cacheWrite": 0, "total": total},
        "toolCalls": 0, "toolResults": 0,
        "cost": 0.0,
        "contextUsage": {"tokens": total, "contextWindow": window, "percent": total as f64 / (window as f64 / 100.0)},
    })
}

fn handle(st: &Shared, wake: &Rc<Notify>, line: &[u8]) {
    let Ok(cmd) = serde_json::from_slice::<Value>(line) else {
        return fail(&Value::Null, "parse", "Failed to parse command");
    };
    let id = cmd["id"].clone();
    let kind = cmd["type"].as_str().unwrap_or_default();
    let text = cmd["message"].as_str().unwrap_or_default().to_owned();
    match kind {
        "prompt" => {
            let mut s = st.borrow_mut();
            if s.compacting {
                drop(s);
                return fail(&id, kind, "Agent is currently compacting.");
            }
            if text == "/handled" || text == "/handled-run" {
                drop(s);
                respond(&id, kind, Some(json!({"disposition": "handled"})));
                if text == "/handled-run" {
                    tokio::task::spawn_local(run(
                        st.clone(),
                        wake.clone(),
                        "independent extension work".into(),
                    ));
                }
                return;
            }
            if !s.streaming {
                s.streaming = true;
                if text.starts_with("fake-prompt-without-receipt:") {
                    // Crash-test gate: consume the prompt into the session,
                    // but never emit a receipt or a turn event for it.
                    append_session(
                        &mut s,
                        &json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": now_ms()}),
                    );
                    return;
                }
                drop(s);
                respond(&id, kind, Some(json!({"disposition": "started"})));
                tokio::task::spawn_local(run(st.clone(), wake.clone(), text));
                return;
            }
            match cmd["streamingBehavior"].as_str() {
                // Pi treats any streamingBehavior other than followUp as steer.
                Some("followUp") => s.follow_up.push_back(text),
                Some(_) => s.steering.push_back(text),
                _ => {
                    drop(s);
                    return fail(
                        &id,
                        kind,
                        "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.",
                    );
                }
            }
            queue_update(&s);
            drop(s);
            respond(&id, kind, Some(json!({"disposition": "queued"})));
        }
        // Queue only, even when idle (S3).
        "steer" | "follow_up" => {
            let mut s = st.borrow_mut();
            if kind == "steer" {
                s.steering.push_back(text)
            } else {
                s.follow_up.push_back(text)
            }
            queue_update(&s);
            drop(s);
            respond(&id, kind, Some(json!({"disposition": "queued"})));
        }
        "abort" => {
            let mut s = st.borrow_mut();
            if !s.streaming {
                drop(s);
                return respond(&id, kind, None);
            }
            // The reply waits for agent_settled, which a dialog-blocked tool
            // delays until the dialog is answered or cancelled.
            s.aborted = true;
            s.abort_replies.push(id);
            drop(s);
            wake.notify_waiters();
        }
        "clear_queue" => {
            let mut s = st.borrow_mut();
            let cleared = json!({"steering": std::mem::take(&mut s.steering), "followUp": std::mem::take(&mut s.follow_up)});
            queue_update(&s);
            drop(s);
            respond(&id, kind, Some(cleared));
        }
        "get_state" => {
            let s = st.borrow();
            let mut data = json!({"model": {"id": s.model_id, "provider": s.model_provider}, "thinkingLevel": s.thinking_level,
                "isStreaming": s.streaming, "isCompacting": s.compacting, "sessionFile": s.session_file, "sessionId": "fake-session",
                "sessionName": s.session_name, "messageCount": s.messages().count(), "pendingMessageCount": s.steering.len() + s.follow_up.len()});
            if s.session_name.is_none() {
                data.as_object_mut().unwrap().remove("sessionName");
            }
            drop(s);
            respond(&id, kind, Some(data));
        }
        "get_session_stats" => {
            let data = stats(&st.borrow());
            respond(&id, kind, Some(data));
        }
        "get_messages" => {
            let data = json!({"messages": st.borrow().messages().collect::<Vec<_>>()});
            respond(&id, kind, Some(data));
        }
        "get_entries" => {
            let s = st.borrow();
            let start = match cmd.get("since") {
                None => 0,
                Some(since) => match s.entries.iter().position(|e| e["id"] == *since) {
                    Some(i) => i + 1,
                    None => {
                        return fail(
                            &id,
                            kind,
                            &format!("Entry not found: {}", since.as_str().unwrap_or_default()),
                        );
                    }
                },
            };
            respond(
                &id,
                kind,
                Some(json!({"entries":s.entries[start..],"leafId":s.leaf})),
            );
        }
        "compact" => {
            let mut s = st.borrow_mut();
            if s.streaming {
                // Pi's compact() awaits abort() before starting manual compaction.
                s.aborted = true;
                s.compact_replies.push(id);
                drop(s);
                wake.notify_waiters();
            } else {
                s.compacting = true;
                drop(s);
                let shared = st.clone();
                tokio::task::spawn_local(async move {
                    finish_compaction(&shared, &id).await;
                });
            }
        }
        "get_commands" => {
            // DEMI_FAKE_COMMANDS_DELAY_MS models slow command discovery.
            let delay = std::env::var("DEMI_FAKE_COMMANDS_DELAY_MS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            if delay > 0 {
                tokio::task::spawn_local(async move {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    respond_commands(&id);
                });
            } else {
                respond_commands(&id);
            }
        }
        "get_available_models" => respond(
            &id,
            kind,
            Some(json!({"models": [
                {"provider": "fake", "id": "fake-1", "name": "Fake Model One", "reasoning": true, "contextWindow": context_window("fake", "fake-1")},
                {"provider": "fake", "id": "fake-2", "name": "Fake Model Two", "reasoning": true, "contextWindow": context_window("fake", "fake-2")}
            ]})),
        ),
        "get_available_thinking_levels" => respond(
            &id,
            kind,
            Some(json!({"levels": ["off", "minimal", "low", "medium", "high"]})),
        ),
        "set_model" => {
            let (provider, model_id) = (
                cmd["provider"].as_str().unwrap_or("fake").to_owned(),
                cmd["modelId"].as_str().unwrap_or("fake-1").to_owned(),
            );
            let model = model_object(&provider, &model_id);
            {
                let mut s = st.borrow_mut();
                s.model_provider = provider;
                s.model_id = model_id;
            }
            respond(&id, kind, Some(model));
        }
        "set_thinking_level" => {
            st.borrow_mut().thinking_level = cmd["level"].as_str().unwrap_or("off").to_owned();
            respond(&id, kind, None);
        }
        "set_session_name" => {
            st.borrow_mut().session_name = cmd["name"].as_str().map(str::to_owned);
            respond(&id, kind, None);
        }
        "export_html" => {
            let path = cmd["outputPath"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    st.borrow()
                        .session_file
                        .as_ref()
                        .map(|file| file.with_extension("html").to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "fake-session.html".into());
            respond(&id, kind, Some(json!({"path": path})));
        }
        "get_last_assistant_text" => {
            let text = st.borrow().last_assistant_text.clone();
            respond(&id, kind, Some(json!({"text": text})));
        }
        // Replies to unknown ids are silently ignored, like Pi.
        "extension_ui_response" => {
            let native = cmd["id"].as_str().unwrap_or_default();
            if let Some(tx) = st.borrow_mut().dialogs.remove(native) {
                let _ = tx.send(cmd.clone());
            }
        }
        _ => fail(&id, kind, &format!("Unknown command: {kind}")),
    }
}

/// Runs the fake on stdin/stdout until stdin closes. `args` are the
/// process arguments (`--session <file>`, `--model [provider/]id` and
/// `--thinking <level>` are read).
pub fn main(args: Vec<String>) {
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    // The fake ignores --extension (and other unneeded flags) rather than
    // loading Pi code. Tests can inject Pi's startup diagnostic here.
    if let Ok(message) = std::env::var("DEMI_FAKE_STARTUP_ERROR") {
        eprintln!("{message}");
        std::process::exit(1);
    }
    let mut state = State {
        session_file: arg("--session").map(PathBuf::from),
        compact_delay_ms: std::env::var("DEMI_FAKE_COMPACT_DELAY_MS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(150),
        model_provider: "fake".into(),
        model_id: "fake-1".into(),
        thinking_level: "minimal".into(),
        ..State::default()
    };
    load_session(&mut state);
    // Like Pi, launch flags win over the session's saved selection.
    if let Some(model) = arg("--model") {
        match model.split_once('/') {
            Some((provider, id)) => {
                state.model_provider = provider.into();
                state.model_id = id.into();
            }
            None => state.model_id = model,
        }
    }
    if let Some(level) = arg("--thinking") {
        state.thinking_level = level;
    }
    if let Ok(path) = std::env::var("DEMI_FAKE_SCRIPT") {
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("DEMI_FAKE_SCRIPT {path}: {e}"));
        let consumed_turns = state
            .messages()
            .filter(|message| message["role"] == "user")
            .count();
        state.script = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad script line {l}: {e}")))
            .skip(consumed_turns)
            .collect();
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async move {
        let st = Rc::new(RefCell::new(state));
        let wake = Rc::new(Notify::new());
        let mut stdin = BufReader::new(tokio::io::stdin());
        let mut line = Vec::new();
        loop {
            line.clear();
            match stdin.read_until(b'\n', &mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.last() == Some(&b'\n') {
                        line.pop();
                    }
                    handle(&st, &wake, &line);
                }
            }
        }
    });
    // Stdin EOF: orderly shutdown, even with a dialog pending.
    eprintln!("demi-fake-pi: stdin closed, exiting");
}
