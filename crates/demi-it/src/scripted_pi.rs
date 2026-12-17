//! Exact, one-shot Pi RPC scripts. No inferred replies or harness state.
//!
//! `steps` is an ordered launch script. Alternatively `cases` contains
//! one-shot sequences, selected by exact first request; a test may append
//! new cases to an atomically replaced file. `reusable` contains literal
//! probe replies. An exchange's `emit` list holds `reply` fields (correlated
//! to the request), raw `record`s, and optional `wait` sockets before
//! deferred output. `disconnect` ends the process after its records.
//! A topic-address fixture may use `$TOPIC_ULID` for a fresh client ID.
//! The rest of the request is still exact and output records echo that ID.
use std::io::{self, BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    #[serde(default)]
    reusable: Vec<Exchange>,
    #[serde(default)]
    steps: Vec<Exchange>,
    #[serde(default)]
    cases: Vec<Vec<Exchange>>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    expect: Value,
    #[serde(default)]
    emit: Vec<Output>,
    #[serde(default)]
    disconnect: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Output {
    Record(Value),
    Reply(Value),
    Wait(PathBuf),
}

const TOPIC_ULID: &str = "$TOPIC_ULID";

impl Exchange {
    fn topic_parts(&self) -> Option<(&str, &str)> {
        self.expect["message"].as_str()?.split_once(TOPIC_ULID)
    }

    fn matches(&self, request: &Value) -> bool {
        let Some((prefix, suffix)) = self.topic_parts() else {
            return self.expect == *request;
        };
        let Some(id) = Self::topic_id(request, prefix, suffix) else {
            return false;
        };
        if id.len() != 26
            || !matches!(id.as_bytes()[0], b'0'..=b'7')
            || !id
                .bytes()
                .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
        {
            return false;
        }
        let mut normalized = request.clone();
        normalized["message"] = self.expect["message"].clone();
        self.expect == normalized
    }

    fn topic_id<'a>(request: &'a Value, prefix: &str, suffix: &str) -> Option<&'a str> {
        request["message"]
            .as_str()?
            .strip_prefix(prefix)?
            .strip_suffix(suffix)
    }

    fn bind_topic(&mut self, request: &Value) {
        fn bind(value: &mut Value, id: &str) {
            match value {
                Value::String(text) if text.contains(TOPIC_ULID) => {
                    *text = text.replace(TOPIC_ULID, id)
                }
                Value::Object(map) => map.values_mut().for_each(|value| bind(value, id)),
                Value::Array(items) => items.iter_mut().for_each(|value| bind(value, id)),
                _ => {}
            }
        }
        let Some((prefix, suffix)) = self.topic_parts() else {
            return;
        };
        let id = Self::topic_id(request, prefix, suffix).expect("matched topic address");
        for output in &mut self.emit {
            if let Output::Record(value) = output {
                bind(value, id);
            }
        }
    }

    fn write(outputs: &[Output], request: &Value, out: &Mutex<impl Write>) -> io::Result<()> {
        let mut out = out.lock().unwrap();
        for output in outputs {
            match output {
                Output::Record(value) => {
                    write_record(&mut *out, &[("type", &value["type"])], value)?
                }
                Output::Reply(fields) => {
                    let id = request
                        .get("id")
                        .filter(|id| id.is_string())
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "correlated reply requires a string request id",
                            )
                        })?;
                    write_record(
                        &mut *out,
                        &[
                            ("type", &json!("response")),
                            ("command", &request["type"]),
                            ("id", id),
                        ],
                        fields,
                    )?;
                }
                Output::Wait(_) => unreachable!("gate handled before writing"),
            }
        }
        out.flush()
    }
}

// The adapter recognizes oversized agent_end and get_entries response
// frames from their retained prefix. Keep the wire headers before payload.
fn write_record(mut out: impl Write, headers: &[(&str, &Value)], value: &Value) -> io::Result<()> {
    let mut sep = "{";
    let fields = value
        .as_object()
        .unwrap()
        .iter()
        .filter_map(|(key, field)| {
            (!headers.iter().any(|(header, _)| header == key)).then_some((key.as_str(), field))
        });
    for (key, field) in headers.iter().copied().chain(fields) {
        write!(out, "{sep}{}:{field}", Value::String(key.into()))?;
        sep = ",";
    }
    writeln!(out, "}}")
}

fn validate(script: &Script) -> Result<(), String> {
    if !script.steps.is_empty() && !script.cases.is_empty() {
        return Err("a script declares ordered steps or independent cases, not both".into());
    }
    for (i, case) in script.cases.iter().enumerate() {
        let first = case.first().ok_or("empty case")?;
        if script.cases[..i]
            .iter()
            .any(|earlier| earlier[0].expect == first.expect)
        {
            return Err(format!("ambiguous case start {}", first.expect));
        }
    }
    for (reusable, step) in script.reusable.iter().map(|s| (true, s)).chain(
        script
            .steps
            .iter()
            .chain(script.cases.iter().flatten())
            .map(|s| (false, s)),
    ) {
        let Some(kind) = step.expect.get("type").and_then(Value::as_str) else {
            return Err("expected a request object with a string type".into());
        };
        if let Some((prefix, suffix)) = step.topic_parts()
            && (kind != "prompt"
                || !prefix.ends_with("\"topicId\":\"")
                || !suffix.starts_with('"')
                || suffix.contains(TOPIC_ULID))
        {
            return Err("$TOPIC_ULID must occupy one prompt address topicId field".into());
        }
        if step.expect.get("_meta").is_some()
            || (kind != "extension_ui_response" && step.expect.get("id").is_some())
        {
            return Err("expectations must omit generated id and _meta".into());
        }
        if kind == "extension_ui_response" && !step.expect["id"].is_string() {
            return Err("extension_ui_response expectation requires a native dialog id".into());
        }
        if reusable
            && (!kind.starts_with("get_")
                || step.disconnect
                || !matches!(step.emit.as_slice(), [Output::Reply(_)]))
        {
            return Err("reusable exchanges must be read-only probes with a literal reply".into());
        }
        for item in &step.emit {
            match item {
                Output::Wait(path) if path.is_absolute() && !step.disconnect => {}
                Output::Record(value) if value["type"].as_str().is_some() => {}
                Output::Reply(fields)
                    if kind != "extension_ui_response"
                        && fields["success"].is_boolean()
                        && ["type", "command", "id"]
                            .iter()
                            .all(|k| fields.get(k).is_none()) => {}
                _ => return Err("invalid scripted output".into()),
            }
        }
    }
    for (i, exchange) in script.reusable.iter().enumerate() {
        if script.reusable[..i]
            .iter()
            .chain(&script.steps)
            .chain(script.cases.iter().flatten())
            .any(|step| step.expect == exchange.expect)
        {
            return Err(format!(
                "ambiguous reusable expectation {}",
                exchange.expect
            ));
        }
    }
    Ok(())
}

fn drive(
    script: Script,
    input: impl BufRead,
    output: impl Write + Send,
    reload: impl Fn() -> Result<Script, String>,
    fatal: impl Fn(&str) + Sync,
) -> Result<(), String> {
    let output = Mutex::new(output);
    std::thread::scope(|scope| {
        let mut deferred = Vec::new();
        let result = drive_requests(script, input, reload, |step, request, reusable| {
            if let Some(index) = step.emit.iter().position(|o| matches!(o, Output::Wait(_))) {
                Exchange::write(&step.emit[..index], &request, &output)
                    .map_err(|e| format!("{} output: {e}", step.expect["type"]))?;
                let output = &output;
                let fatal = &fatal;
                deferred.push(scope.spawn(move || {
                    let result = (|| {
                        let mut pending = &step.emit[index..];
                        while let [Output::Wait(path), rest @ ..] = pending {
                            wait_for_gate(path)?;
                            let next = rest
                                .iter()
                                .position(|o| matches!(o, Output::Wait(_)))
                                .unwrap_or(rest.len());
                            Exchange::write(&rest[..next], &request, output).map_err(|e| {
                                format!("{} gated output: {e}", step.expect["type"])
                            })?;
                            pending = &rest[next..];
                        }
                        Ok::<(), String>(())
                    })();
                    if let Err(error) = &result {
                        fatal(error);
                    }
                    result
                }));
            } else {
                if let Err(error) = Exchange::write(&step.emit, &request, &output)
                    && !(reusable && error.kind() == io::ErrorKind::BrokenPipe)
                {
                    return Err(format!("{} output: {error}", step.expect["type"]));
                }
                // Demid can close stdout while stopping after a read-only
                // probe. Keep reading so EOF still validates mandatory steps.
            }
            Ok(())
        });
        if let Err(error) = &result {
            fatal(error);
        }
        for pending in deferred {
            pending
                .join()
                .map_err(|_| "gated output thread panicked")??;
        }
        result
    })
}

fn wait_for_gate(path: &Path) -> Result<(), String> {
    let result = (|| {
        let mut stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        stream.read_exact(&mut [0])
    })();
    result.map_err(|error| format!("gate {}: {error}", path.display()))
}

fn drive_requests(
    script: Script,
    input: impl BufRead,
    reload: impl Fn() -> Result<Script, String>,
    mut emit: impl FnMut(Exchange, Value, bool) -> Result<(), String>,
) -> Result<(), String> {
    validate(&script)?;
    let ordered = !script.steps.is_empty();
    let mut steps = std::collections::VecDeque::from(script.steps);
    let mut cases = script.cases;
    let mut consumed = Vec::new();
    for line in input.lines() {
        let line = line.map_err(|e| e.to_string())?;
        let request: Value = serde_json::from_str(&line).map_err(|e| format!("bad RPC: {e}"))?;
        let mut expected = request.clone();
        let Some(fields) = expected.as_object_mut() else {
            return Err("RPC is not an object".into());
        };
        if fields.get("type") != Some(&json!("extension_ui_response")) {
            fields.remove("id");
        }
        fields.remove("_meta");
        let (mut step, reusable) = if steps.front().is_some_and(|step| step.matches(&expected)) {
            (steps.pop_front().unwrap(), false)
        } else if let Some(step) = script.reusable.iter().find(|step| step.expect == expected) {
            (step.clone(), true)
        } else if !ordered && steps.is_empty() {
            let matches = |case: &Vec<Exchange>| {
                case[0].matches(&expected) && !consumed.contains(&case[0].expect)
            };
            if !cases.iter().any(matches) {
                let updated = reload()?;
                validate(&updated)?;
                cases = updated.cases;
            }
            let mut indices = cases.iter().enumerate().filter(|(_, case)| matches(case));
            let Some((index, _)) = indices.next() else {
                return Err(format!("unexpected RPC {expected}; no declared case"));
            };
            if indices.next().is_some() {
                return Err(format!("ambiguous case for {expected}"));
            }
            consumed.push(cases[index][0].expect.clone());
            steps = cases.swap_remove(index).into();
            (steps.pop_front().unwrap(), false)
        } else {
            return Err(format!(
                "unexpected RPC {expected}; next expected: {}",
                steps
                    .front()
                    .map_or("<none>".into(), |e| e.expect.to_string())
            ));
        };
        let disconnect = step.disconnect;
        step.bind_topic(&request);
        emit(step, request, reusable)?;
        if disconnect {
            break;
        }
    }
    match steps.pop_front() {
        Some(step) => Err(format!("script ended before expected RPC {}", step.expect)),
        None => Ok(()),
    }
}

/// Check a test-authored script before publishing it to a running peer.
pub fn validate_script(script: &Value) -> Result<(), String> {
    let script = Script::deserialize(script).map_err(|e| e.to_string())?;
    validate(&script)
}

/// Run an explicitly selected script over stdin/stdout. `fatal` must report
/// and exit the test process; in particular a failed gate must not keep the
/// foreground blocked reading stdin.
pub fn run(path: &Path, fatal: impl Fn(&str) + Sync) -> Result<(), String> {
    let load = || {
        let script = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut script: Script = serde_json::from_slice(&script)
            .map_err(|e| format!("invalid script {}: {e}", path.display()))?;
        // Pi reports the selected file even before it has written an entry.
        // Resolve only the explicit reusable telemetry fixture's placeholder.
        for exchange in &mut script.reusable {
            if exchange.expect["type"] == "get_state" {
                for output in &mut exchange.emit {
                    if let Output::Reply(reply) = output
                        && reply["data"]["sessionFile"] == "$PI_SESSION_FILE"
                    {
                        let mut argv = std::env::args_os().skip_while(|a| a != "--session");
                        reply["data"]["sessionFile"] = json!(argv.nth(1).map(PathBuf::from));
                    }
                }
            }
        }
        Ok(script)
    };
    drive(load()?, io::stdin().lock(), io::stdout(), load, |error| {
        fatal(&format!("{}: {error}", path.display()));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(steps: Value) -> Script {
        serde_json::from_value(json!({"steps":steps})).unwrap()
    }

    fn ignore_error(_: &str) {}

    fn no_reload() -> Result<Script, String> {
        Ok(script(json!([])))
    }

    #[test]
    fn preserves_output_order_and_correlates_only_the_rpc_reply() {
        let s = script(json!([
            {"expect":{"type":"prompt","message":"hello"},"emit":[
                {"record":{"type":"agent_start"}},
                {"reply":{"success":true,"data":{"disposition":"started"}}}
            ]},
            {"expect":{"type":"extension_ui_response","id":"dialog","value":"yes"},"disconnect":true}
        ]));
        let input = concat!(
            "{\"id\":\"rpc-id\",\"type\":\"prompt\",\"message\":\"hello\",\"_meta\":{}}\n",
            "{\"type\":\"extension_ui_response\",\"id\":\"dialog\",\"value\":\"yes\"}\n"
        );
        let mut output = Vec::new();
        drive(s, input.as_bytes(), &mut output, no_reload, ignore_error).unwrap();
        assert!(output.starts_with(b"{\"type\":\"agent_start\"}\n{\"type\":\"response\",\"command\":\"prompt\",\"id\":\"rpc-id\",\""));
        let lines: Vec<Value> = output
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        assert_eq!(
            lines,
            [
                json!({"type":"agent_start"}),
                json!({"type":"response","command":"prompt","id":"rpc-id","success":true,"data":{"disposition":"started"}})
            ]
        );
    }

    #[test]
    fn a_consumed_request_cannot_match_twice() {
        let s = script(json!([{"expect":{"type":"abort"}}]));
        let input = b"{\"type\":\"abort\",\"id\":\"d1\"}\n{\"type\":\"abort\",\"id\":\"d2\"}\n";
        let error = drive(s, &input[..], io::sink(), no_reload, ignore_error).unwrap_err();
        assert!(error.contains("unexpected RPC") && error.contains("<none>"));
    }

    #[test]
    fn new_cases_are_read_without_rearming_consumed_requests() {
        let hold = json!({"expect":{"type":"prompt","message":"one"}});
        let next = json!({"expect":{"type":"prompt","message":"two"}});
        let initial = serde_json::from_value(json!({"cases":[[hold]]})).unwrap();
        let updated = || Ok(serde_json::from_value(json!({"cases":[[hold],[next]]})).unwrap());
        let input = concat!(
            "{\"type\":\"prompt\",\"message\":\"one\"}\n",
            "{\"type\":\"prompt\",\"message\":\"two\"}\n",
            "{\"type\":\"prompt\",\"message\":\"one\"}\n"
        );
        let error =
            drive(initial, input.as_bytes(), io::sink(), updated, ignore_error).unwrap_err();
        assert!(error.contains("unexpected RPC") && error.contains("one"));
    }

    #[test]
    fn gate_failure_is_reported_while_input_remains_open() {
        let script = script(json!([{
            "expect":{"type":"get_commands"}, "emit":[{"wait":"/dev/null/no-socket"}]
        }]));
        let (mut test, input) = UnixStream::pair().unwrap();
        let (error, diagnostic) = std::sync::mpsc::channel();
        let peer = std::thread::spawn(move || {
            drive(
                script,
                io::BufReader::new(input),
                io::sink(),
                no_reload,
                |failure| {
                    error.send(failure.to_owned()).unwrap();
                },
            )
        });
        test.write_all(b"{\"type\":\"get_commands\"}\n").unwrap();
        let failure = diagnostic.recv_timeout(Duration::from_secs(5));
        drop(test);
        assert!(peer.join().unwrap().is_err());
        assert!(failure.unwrap().contains("gate /dev/null/no-socket"));
    }

    #[test]
    fn reusable_requests_cannot_hide_an_ordered_expectation() {
        let exchange = json!({"expect":{"type":"get_state"},"emit":[{"reply":{"success":true}}]});
        let s = serde_json::from_value(json!({"reusable":[exchange], "steps":[exchange]})).unwrap();
        let error = drive(s, &b""[..], io::sink(), no_reload, ignore_error).unwrap_err();
        assert!(error.contains("ambiguous reusable expectation"));
    }

    #[test]
    fn closed_output_only_allows_optional_probes_and_still_checks_ordered_eof() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let probe = json!({"expect":{"type":"get_state"},"emit":[{"reply":{"success":true}}]});
        let prompt = json!({"expect":{"type":"prompt","message":"task"},"emit":[{"reply":{"success":true}}]});
        let probe_input = b"{\"type\":\"get_state\",\"id\":\"id\"}\n";
        let script =
            |steps| serde_json::from_value(json!({"reusable":[probe],"steps":steps})).unwrap();
        drive(
            script(json!([])),
            &probe_input[..],
            Closed,
            no_reload,
            ignore_error,
        )
        .unwrap();
        let error = drive(
            script(json!([prompt])),
            &probe_input[..],
            Closed,
            no_reload,
            ignore_error,
        )
        .unwrap_err();
        assert!(error.contains("script ended before expected RPC"));
        let error = drive(
            script(json!([prompt])),
            &b"{\"type\":\"prompt\",\"message\":\"task\",\"id\":\"id\"}\n"[..],
            Closed,
            no_reload,
            ignore_error,
        )
        .unwrap_err();
        assert!(error.starts_with("\"prompt\" output:"));
    }

    #[test]
    fn rejects_unexpected_and_missing_requests_including_native_ids() {
        let steps = json!([{"expect":{"type":"extension_ui_response","id":"correct"}}]);
        let error = drive(
            script(steps.clone()),
            &b""[..],
            io::sink(),
            no_reload,
            ignore_error,
        )
        .unwrap_err();
        assert!(error.contains("script ended before"));
        let error = drive(
            script(steps),
            &b"{\"type\":\"extension_ui_response\",\"id\":\"wrong\"}\n"[..],
            io::sink(),
            no_reload,
            ignore_error,
        )
        .unwrap_err();
        assert!(
            error.contains("unexpected RPC")
                && error.contains("correct")
                && error.contains("wrong")
        );
    }
}
