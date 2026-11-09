//! Launching and driving `pi --mode rpc` (REFERENCE › Pi RPC).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use demi_protocol::acp::{Notice, NoticeSeverity, SessionUpdate};
use demi_protocol::agent::{HarnessId, McpSel, SessionRef};
use demi_protocol::control::{AgentCommand as CommandInfo, CompactResult, ModelInfo, SessionStats};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::{AgentId, Timestamp};
use demi_protocol::meta::Origin;

use super::{Decoded, PiCodec, commands, entry_tail, hydrate_entries};
use crate::command::AgentCommand;
use crate::driver::{
    ClearedMessage, ControlResponse, Driver, EncodedCommand, Harness, Idle, Launch, Output,
    PromptDisposition,
};

/// Native tools registered by the embedded Demi Pi extension.
pub const DEMI_BRIDGE_TOOL_NAMES: [&str; 9] = [
    "dispatch", "send", "agents", "stop", "remove", "wait", "result", "inbox", "answer",
];

/// Add Demi's tools to a plain allowlist. Pi modifiers are a different CLI
/// mode, so preserve any modifier list unchanged (including invalid mixtures).
pub fn tools_with_bridge(tools: &str) -> String {
    let names: Vec<&str> = tools
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if names
        .iter()
        .any(|name| name.starts_with('+') || name.starts_with('-'))
    {
        return tools.to_owned();
    }

    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for name in names.into_iter().chain(DEMI_BRIDGE_TOOL_NAMES) {
        if seen.insert(name) {
            result.push(name);
        }
    }
    result.join(",")
}

#[derive(Debug, Clone)]
pub struct PiHarness {
    /// The Pi command; Demi appends `--mode rpc --session …`.
    pub command: Vec<String>,
    /// Holds `pi-sessions/<agent>/`.
    pub data: PathBuf,
}

impl PiHarness {
    /// `DEMI_PI_COMMAND` (a JSON string array) overrides `pi`.
    pub fn from_env(data: &Path) -> Result<Self, String> {
        let command = match std::env::var("DEMI_PI_COMMAND") {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("DEMI_PI_COMMAND: {e}"))?,
            Err(_) => vec!["pi".into()],
        };
        Ok(PiHarness {
            command,
            data: data.to_owned(),
        })
    }

    /// Pi's `--session-dir` for one agent; never deleted automatically.
    pub fn session_dir(&self, agent: &AgentId) -> PathBuf {
        self.data.join("pi-sessions").join(&agent.0)
    }
}

impl Harness for PiHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }

    fn new_session(&self, agent: &AgentId) -> SessionRef {
        SessionRef::Pi {
            session_file: self.session_dir(agent).join(format!("{agent}.jsonl")),
        }
    }

    /// The same flags for every Pi launch Demi makes, headless or attached.
    fn argv(&self, l: &Launch) -> Result<Vec<String>, String> {
        let SessionRef::Pi { session_file } = l.session else {
            return Err("not a Pi session".into());
        };
        let dir = session_file.parent().ok_or("bad session path")?;
        let extension = super::bridge::install(&self.data)?;
        std::fs::create_dir_all(dir).map_err(|e| format!("pi session dir: {e}"))?;
        let mut argv = self.command.clone();
        if l.headless {
            argv.extend(["--mode".into(), "rpc".into()]);
        }
        argv.extend([
            "--session".into(),
            session_file.to_string_lossy().into_owned(),
            "--session-dir".into(),
            self.session_dir(l.agent).to_string_lossy().into_owned(),
            "--extension".into(),
            extension.to_string_lossy().into_owned(),
        ]);
        if let Some(m) = l.model {
            argv.extend(["--model".into(), m.into()]);
        }
        if let Some(t) = l.thinking {
            argv.extend(["--thinking".into(), t.into()]);
        }
        if let Some(tools) = l.tools {
            argv.extend(["--tools".into(), tools_with_bridge(tools)]);
        }
        // `--tools -name` only removes Pi's built-in tools; `--exclude-tools`
        // also removes extension tools (Pi 1.4.0, REFERENCE).
        if !l.exclude_tools.is_empty() {
            argv.extend(["--exclude-tools".into(), l.exclude_tools.join(",")]);
        }
        match l.mcp {
            Some(McpSel::Names(names)) => argv.extend(["--mcp".into(), names.join(",")]),
            Some(McpSel::None) => argv.extend(["--mcp".into(), String::new()]),
            Some(McpSel::Inherit) | None => {}
        }
        Ok(argv)
    }

    fn driver(&self, agent: AgentId, launch: u32, cwd: PathBuf) -> Box<dyn Driver> {
        Box::new(PiDriver {
            codec: PiCodec::new(agent.clone(), launch, agent.0.clone(), cwd.clone()),
            agent,
            cwd,
            hydrating: None,
        })
    }

    fn builtin_commands(&self) -> Vec<CommandInfo> {
        commands::builtin_commands()
    }

    fn validate_prompt(&self, text: &str) -> Result<(), String> {
        commands::validate_prompt(text)
    }

    fn entry_tail(&self, session: &SessionRef) -> Option<String> {
        let SessionRef::Pi { session_file } = session else {
            return None;
        };
        entry_tail(&std::fs::read(session_file).ok()?)
    }
}

pub struct PiDriver {
    codec: PiCodec,
    agent: AgentId,
    cwd: PathBuf,
    /// The `since` of the logged `get_entries` awaiting its answer.
    hydrating: Option<Option<String>>,
}

impl Driver for PiDriver {
    fn send_id(&self, line: &str) -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        (v["type"] == "prompt")
            .then(|| v["id"].as_str().map(str::to_owned))
            .flatten()
    }

    fn encode(&mut self, cmd: &AgentCommand) -> Result<EncodedCommand, String> {
        self.codec
            .encode_with_responses(cmd)
            .map_err(|e| e.to_string())
    }

    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Output> {
        let mut out = Vec::new();
        // Texts Demi itself queued (result/request pushes) that this record's
        // clear_queue removed: they go back to pending, not to the owner.
        let mut internal: Vec<String> = Vec::new();
        // Texts other agents or the director sent: never the owner's draft.
        let mut sent: Vec<ClearedMessage> = Vec::new();
        for d in self.codec.decode(line, at) {
            match d {
                Decoded::Event(e) => out.push(Output::Event(e)),
                Decoded::Settled(s) => out.push(Output::Settled(s)),
                Decoded::TurnEnded => out.push(Output::TurnEnded),
                // A queued prompt is accepted only once Pi consumes it.
                Decoded::Consumed(id) => out.push(Output::Accepted { id, result: Ok(()) }),
                Decoded::Cleared {
                    id,
                    text,
                    origin,
                    follow_up,
                } => {
                    match origin {
                        Some(Origin::Demi) => internal.push(text),
                        Some(origin @ (Origin::Agent | Origin::Director | Origin::Harness)) => sent
                            .push(ClearedMessage {
                                text,
                                follow_up,
                                origin,
                            }),
                        Some(Origin::Human) | None => {}
                    }
                    out.push(Output::Accepted {
                        id,
                        result: Err("removed from Pi's queue before it ran".into()),
                    });
                }
                Decoded::Response(r) if r.command == "prompt" => {
                    if let Some(response) = control_response(&r) {
                        out.push(response);
                    }
                    // `queued` is not consumption: an interrupt's clear_queue,
                    // a kill or a forced attach can still drop it. Its receipt
                    // is `Consumed` (or `Cleared`/exit as a refusal).
                    let queued = r.success && r.data["disposition"] == "queued";
                    if let Some(id) = r.id
                        && !queued
                    {
                        out.push(Output::Accepted {
                            id,
                            result: if r.success {
                                Ok(())
                            } else {
                                Err(r.error.unwrap_or_else(|| "prompt refused".into()))
                            },
                        });
                    }
                }
                Decoded::Response(r) if r.command == "get_state" => {
                    out.push(Output::Probed);
                    if let Some(response) = control_response(&r) {
                        out.push(response);
                    }
                }
                Decoded::Response(r) if r.command == "get_entries" => {
                    let Some(since) = self.hydrating.take() else {
                        continue;
                    };
                    out.push(Output::Hydrated(if r.success {
                        hydrate_entries(
                            self.agent.clone(),
                            &self.cwd,
                            &r.data,
                            since.as_deref(),
                            at,
                        )
                    } else {
                        Err(r.error.unwrap_or_else(|| "get_entries refused".into()))
                    }));
                }
                Decoded::Response(r) if r.command == "clear_queue" => {
                    // Pi answers `{steering:[…], followUp:[…]}`; steers were due first.
                    let (mut owner, mut others) = (Vec::new(), Vec::new());
                    for (key, follow_up) in [("steering", false), ("followUp", true)] {
                        for v in r.data[key].as_array().into_iter().flatten() {
                            let Some(text) = v.as_str() else { continue };
                            if let Some(i) = internal.iter().position(|t| t == text) {
                                internal.remove(i);
                            } else if let Some(i) = sent
                                .iter()
                                .position(|m| m.text == text && m.follow_up == follow_up)
                            {
                                others.push(sent.remove(i));
                            } else {
                                owner.push(text.to_owned());
                            }
                        }
                    }
                    out.push(Output::QueueCleared { owner, others });
                }
                Decoded::Response(r) => {
                    if let Some(response) = control_response(&r) {
                        out.push(response);
                    }
                }
            }
        }
        out
    }

    fn decode_oversized(&mut self, head: &[u8], bytes: u64, at: Timestamp) -> Vec<Output> {
        // A whole session can outgrow the cap: fail the hydration with its
        // real reason, once, instead of the generic warning.
        if self.hydrating.is_some() && contains(head, br#""command":"get_entries""#) {
            self.hydrating = None;
            let mut out: Vec<Output> = self
                .codec
                .expire(at)
                .into_iter()
                .map(Output::Event)
                .collect();
            let reason = format!(
                "response {:.1} MB exceeds the 8 MiB record cap",
                bytes as f64 / 1e6
            );
            let notice = Notice::new(
                NoticeSeverity::Warning,
                "couldn't load Pi's session after attach",
            )
            .description(Some(format!(
                "{reason}; the agent continues, see Pi's session file"
            )));
            out.push(Output::Event(AgentEvent::Update(SessionUpdate::Notice(
                notice,
            ))));
            out.push(Output::Hydrated(Err(format!(
                "couldn't load Pi's session after attach: {reason}"
            ))));
            return out;
        }
        self.codec
            .decode_oversized(head, bytes, at)
            .into_iter()
            .filter_map(|d| match d {
                Decoded::Event(e) => Some(Output::Event(e)),
                _ => None,
            })
            .collect()
    }

    fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent> {
        if let Ok(r) = serde_json::from_slice::<serde_json::Value>(line)
            && r["type"] == "get_entries"
        {
            self.hydrating = Some(r["since"].as_str().map(str::to_owned));
        }
        self.codec.decode_input(line, at)
    }

    fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent> {
        self.codec.expire(now)
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        self.codec.next_deadline()
    }

    fn finish(&mut self) -> Vec<AgentEvent> {
        self.codec.finish()
    }

    fn set_rate_limit_patterns(&mut self, patterns: &[String]) {
        self.codec.set_rate_limit_patterns(patterns);
    }

    fn is_busy(&self) -> bool {
        self.codec.is_busy()
    }

    fn run_generation(&self) -> u64 {
        self.codec.run_generation()
    }

    fn has_open_requests(&self) -> bool {
        self.codec.open_dialogs().next().is_some()
    }

    /// Pi handles RPC commands concurrently: `get_state` can read idle during
    /// prompt input or auth preflight. Idle is confirmed only by a sample
    /// requested after every prompt's own receipt.
    fn idle(&self) -> Idle {
        if self.codec.idle_confirmed() && !self.codec.is_busy() {
            Idle::Confirmed
        } else if self.codec.awaiting_receipts() {
            Idle::AwaitingReceipts
        } else {
            Idle::Unconfirmed
        }
    }
}

fn control_response(response: &super::PiResponse) -> Option<Output> {
    let request_id = response.id.clone()?;
    let result = if !response.success {
        Err(response
            .error
            .clone()
            .unwrap_or_else(|| format!("Pi refused {}", response.command)))
    } else {
        match response.command.as_str() {
            "prompt" => {
                let disposition = match response.data["disposition"].as_str() {
                    Some("started") => PromptDisposition::Started,
                    Some("queued") => PromptDisposition::Queued,
                    Some("handled") => PromptDisposition::Handled,
                    Some(other) => PromptDisposition::Unknown(other.to_owned()),
                    None => PromptDisposition::Unknown("missing".into()),
                };
                Ok(ControlResponse::Prompt(disposition))
            }
            "get_commands" => Ok(ControlResponse::Commands(commands::discover_commands(
                &response.data,
            ))),
            "get_available_models" => parse_models(&response.data).map(ControlResponse::Models),
            "get_available_thinking_levels" => response.data["levels"]
                .as_array()
                .map(|levels| {
                    levels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .map(ControlResponse::ThinkingLevels)
                .ok_or_else(|| "Pi omitted available thinking levels".to_owned()),
            "compact" => serde_json::from_value::<CompactResult>(response.data.clone())
                .map(ControlResponse::Compact)
                .map_err(|e| format!("decode Pi compact response: {e}")),
            "set_model" => model_info(&response.data)
                .map(ControlResponse::ModelChanged)
                .ok_or_else(|| "Pi omitted the selected model".to_owned()),
            "set_thinking_level" => Ok(ControlResponse::ThinkingChanged),
            "get_state" => Ok(ControlResponse::SessionState {
                model: response.data["model"]
                    .as_object()
                    .and_then(|_| model_info(&response.data["model"]))
                    .map(|model| format!("{}/{}", model.provider, model.id)),
                thinking: response.data["thinkingLevel"].as_str().map(str::to_owned),
                session_name: response.data["sessionName"].as_str().map(str::to_owned),
            }),
            "get_session_stats" => serde_json::from_value::<SessionStats>(response.data.clone())
                .map(ControlResponse::SessionStats)
                .map_err(|e| format!("decode Pi session stats: {e}")),
            "set_session_name" => Ok(ControlResponse::SessionNamed),
            "export_html" => response.data["path"]
                .as_str()
                .map(|path| ControlResponse::Exported(path.to_owned()))
                .ok_or_else(|| "Pi omitted the exported path".to_owned()),
            "get_last_assistant_text" => Ok(ControlResponse::AssistantText(
                response.data["text"].as_str().map(str::to_owned),
            )),
            _ => return None,
        }
    };
    Some(Output::Control { request_id, result })
}

fn parse_models(data: &Value) -> Result<Vec<ModelInfo>, String> {
    data["models"]
        .as_array()
        .ok_or_else(|| "Pi omitted available models".to_owned())?
        .iter()
        .map(|model| {
            model_info(model).ok_or_else(|| "Pi returned a model without provider/id".to_owned())
        })
        .collect()
}

fn model_info(model: &Value) -> Option<ModelInfo> {
    Some(ModelInfo {
        provider: model["provider"].as_str()?.to_owned(),
        id: model["id"].as_str()?.to_owned(),
        name: model["name"].as_str().map(str::to_owned),
        reasoning: model["reasoning"].as_bool().unwrap_or(false),
        context_window: model["contextWindow"].as_u64(),
    })
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::SendMode;
    use demi_protocol::control::{CommandAction, CommandSource};
    use serde_json::json;

    fn harness(dir: &Path) -> PiHarness {
        PiHarness {
            command: vec!["pi".into()],
            data: dir.join("data"),
        }
    }

    #[test]
    fn ntfy_run_generation_ignores_compaction_retries_and_idle_probes() {
        let dir = tempfile::tempdir().unwrap();
        let mut driver = harness(dir.path()).driver("agent".into(), 1, dir.path().to_path_buf());
        let at = demi_protocol::ids::Timestamp(1);
        for value in [
            json!({"type":"compaction_start","reason":"manual"}),
            json!({"type":"compaction_end","result":{"summary":"done"}}),
        ] {
            driver.decode(&serde_json::to_vec(&value).unwrap(), at);
        }
        assert_eq!(driver.run_generation(), 0);
        driver.decode(br#"{"type":"agent_start"}"#, at);
        assert_eq!(driver.run_generation(), 1);
        let probe = driver.encode(&AgentCommand::GetState).unwrap();
        driver.decode_input(probe.lines[0].as_bytes(), at);
        driver.decode(&serde_json::to_vec(&json!({"type":"response","command":"get_state","id":probe.response_ids[0],"success":true,"data":{"isStreaming":false,"isCompacting":false,"pendingMessageCount":0}})).unwrap(), at);
        for value in [
            json!({"type":"auto_retry_start","attempt":1,"maxAttempts":2,"delayMs":1,"errorMessage":"network"}),
            json!({"type":"agent_start"}),
            json!({"type":"compaction_start","reason":"automatic"}),
            json!({"type":"compaction_end","result":{"summary":"done"}}),
        ] {
            driver.decode(&serde_json::to_vec(&value).unwrap(), at);
        }
        assert_eq!(
            driver.run_generation(),
            1,
            "low-level retry is the same unsettled run"
        );
        driver.decode(br#"{"type":"agent_settled","aborted":false}"#, at);
        driver.decode(br#"{"type":"compaction_start","reason":"manual"}"#, at);
        driver.decode(
            br#"{"type":"compaction_end","result":{"summary":"done"}}"#,
            at,
        );
        assert_eq!(driver.run_generation(), 1);
        driver.decode(br#"{"type":"agent_start"}"#, at);
        assert_eq!(driver.run_generation(), 2);
    }

    #[test]
    fn exclude_tools_become_one_pi_flag_only_when_set() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        let agent = AgentId::from("a");
        let session = h.new_session(&agent);
        let excluded = ["subagent".to_owned(), "other".to_owned()];
        let launch = |exclude_tools| Launch {
            agent: &agent,
            session: &session,
            model: None,
            thinking: None,
            tools: None,
            exclude_tools,
            mcp: None,
            headless: true,
        };
        let argv = h.argv(&launch(&excluded)).unwrap();
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--exclude-tools", "subagent,other"])
        );
        let argv = h.argv(&launch(&[])).unwrap();
        assert!(!argv.iter().any(|arg| arg == "--exclude-tools"));
    }

    #[test]
    fn argv_keeps_the_session_and_launch_options_on_every_launch() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        let agent = AgentId::from("a");
        let session = h.new_session(&agent);
        let launch = |headless, tools, mcp| Launch {
            agent: &agent,
            session: &session,
            model: Some("provider/model"),
            thinking: Some("high"),
            tools,
            exclude_tools: &[],
            mcp,
            headless,
        };
        let named_mcp = McpSel::Names(vec!["linear".into(), "github".into()]);
        let argv = h
            .argv(&launch(true, Some("read,edit"), Some(&named_mcp)))
            .unwrap();
        let sessions = dir.path().join("data/pi-sessions/a");
        assert_eq!(argv[..3], ["pi", "--mode", "rpc"]);
        assert!(argv.contains(&sessions.join("a.jsonl").to_string_lossy().into_owned()));
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--model", "provider/model"])
        );
        assert!(argv.windows(2).any(|pair| pair == ["--thinking", "high"]));
        assert!(argv.windows(2).any(|pair| {
            pair == [
                "--tools",
                "read,edit,dispatch,send,agents,stop,remove,wait,result,inbox,answer",
            ]
        }));
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--mcp", "linear,github"])
        );
        // Pi discovers the owner's APPEND_SYSTEM.md itself; the flag would
        // suppress that discovery.
        assert!(!argv.iter().any(|arg| arg == "--append-system-prompt"));
        let extension = argv
            .windows(2)
            .find(|pair| pair[0] == "--extension")
            .map(|pair| PathBuf::from(&pair[1]))
            .expect("headless Pi launch has bridge extension");
        assert!(extension.ends_with("index.ts"));
        assert!(extension.is_file());
        assert!(sessions.is_dir());

        let attached = h
            .argv(&launch(false, Some("+codemode,-write"), Some(&named_mcp)))
            .unwrap();
        assert!(!attached.contains(&"rpc".into()));
        assert!(
            attached
                .windows(2)
                .any(|pair| pair == ["--tools", "+codemode,-write"])
        );
        assert!(!attached.iter().any(|arg| arg == "--append-system-prompt"));
        let attached_allowlist = h
            .argv(&launch(false, Some("read"), Some(&named_mcp)))
            .unwrap();
        assert!(attached_allowlist.windows(2).any(|pair| {
            pair == [
                "--tools",
                "read,dispatch,send,agents,stop,remove,wait,result,inbox,answer",
            ]
        }));
        let inherited = McpSel::Inherit;
        let inherited_argv = h.argv(&launch(true, None, Some(&inherited))).unwrap();
        assert!(!inherited_argv.iter().any(|arg| arg == "--mcp"));
        let none = McpSel::None;
        let none_argv = h.argv(&launch(false, None, Some(&none))).unwrap();
        assert!(none_argv.windows(2).any(|pair| pair == ["--mcp", ""]));

        let attached_extension = attached
            .windows(2)
            .find(|pair| pair[0] == "--extension")
            .map(|pair| PathBuf::from(&pair[1]))
            .expect("attached Pi launch has bridge extension");
        assert_eq!(attached_extension, extension);
    }

    #[test]
    fn plain_tool_allowlists_get_bridge_names_but_modifiers_stay_unchanged() {
        assert_eq!(
            tools_with_bridge("read, edit, dispatch"),
            "read,edit,dispatch,send,agents,stop,remove,wait,result,inbox,answer"
        );
        assert_eq!(tools_with_bridge("+codemode,-write"), "+codemode,-write");
        assert_eq!(tools_with_bridge("read,+codemode"), "read,+codemode");
    }

    #[test]
    fn hydration_since_comes_from_the_logged_request() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let input = d
            .encode(&AgentCommand::Hydrate {
                since: Some("leaf".into()),
            })
            .unwrap()
            .lines
            .remove(0);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&input).unwrap(),
            serde_json::json!({"id":"d1","type":"get_entries","since":"leaf"})
        );
        let reply = serde_json::json!({"type":"response","command":"get_entries","id":"d1","success":true,
            "data":{"entries":[{"type":"message","id":"new","parentId":"leaf","message":{"role":"user","content":"attached"}}],"leafId":"new"}}).to_string();
        // Unrequested answers are ignored; the logged request arms one.
        assert!(d.decode(reply.as_bytes(), Timestamp(2)).is_empty());
        d.decode_input(input.as_bytes(), Timestamp(1));
        let out = d.decode(reply.as_bytes(), Timestamp(2));
        assert!(matches!(&out[..], [Output::Hydrated(Ok(h))] if h.entries.len() == 1));
        assert!(d.decode(reply.as_bytes(), Timestamp(2)).is_empty());
    }

    #[test]
    fn an_oversized_get_entries_answer_fails_the_hydration() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        // Pi's own field order.
        let head =
            br#"{"id":"d1","type":"response","command":"get_entries","success":true,"data":{"#;
        let is_notice = |o: &Output, title: &str| matches!(o, Output::Event(AgentEvent::Update(SessionUpdate::Notice(n))) if n.title == title);
        // Unrequested: just the generic warning.
        let out = d.decode_oversized(head, 9_400_000, Timestamp(2));
        assert!(
            matches!(&out[..], [o] if is_notice(o, "dropped an oversized Pi record")),
            "{out:?}"
        );
        let input = d
            .encode(&AgentCommand::Hydrate { since: None })
            .unwrap()
            .lines
            .remove(0);
        d.decode_input(input.as_bytes(), Timestamp(1));
        let out = d.decode_oversized(head, 9_400_000, Timestamp(2));
        let [notice, Output::Hydrated(Err(e))] = &out[..] else {
            panic!("{out:?}");
        };
        assert!(
            is_notice(notice, "couldn't load Pi's session after attach"),
            "{notice:?}"
        );
        assert_eq!(
            e,
            "couldn't load Pi's session after attach: response 9.4 MB exceeds the 8 MiB record cap"
        );
        // A huge agent_end is silent.
        let end = br#"{"type":"agent_end","messages":[{"role":"user""#;
        assert!(d.decode_oversized(end, 9 << 20, Timestamp(3)).is_empty());
    }

    #[test]
    fn command_catalog_and_handled_prompt_are_normalized() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let encoded = d.encode(&AgentCommand::GetCommands).unwrap();
        assert_eq!(encoded.response_ids, ["d1".to_owned()]);
        let reply = r#"{"type":"response","id":"d1","command":"get_commands","success":true,"data":{"commands":[
            {"name":"review:1","source":"extension"},
            {"name":"skill:review","source":"skill"},
            {"name":"panel","source":"extension","description":"Uses ui.custom()"}
        ]}}"#;
        let [
            Output::Control {
                result: Ok(ControlResponse::Commands(commands)),
                ..
            },
        ] = &d.decode(reply.as_bytes(), Timestamp(2))[..]
        else {
            panic!("unexpected output");
        };
        assert_eq!(commands[0].name, "review:1");
        assert_eq!(commands[1].source, CommandSource::Skill);
        assert_eq!(commands[2].action, CommandAction::AttachOnly);
        assert!(commands.iter().any(|command| {
            command.name == "compact" && command.action == CommandAction::Compact
        }));

        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let encoded = d
            .encode(&AgentCommand::Send {
                text: "/handled".into(),
                mode: SendMode::Auto,
                origin: demi_protocol::meta::Origin::Human,
            })
            .unwrap();
        assert_eq!(encoded.response_ids, ["d1".to_owned()]);
        let reply = r#"{"type":"response","id":"d1","command":"prompt","success":true,"data":{"disposition":"handled"}}"#;
        assert!(matches!(
            &d.decode(reply.as_bytes(), Timestamp(2))[..],
            [Output::Control {
                result: Ok(ControlResponse::Prompt(PromptDisposition::Handled)),
                ..
            }, Output::Accepted { id, result: Ok(()) }] if id == "d1"
        ));
    }

    #[test]
    fn responses_become_probe_and_hydration_outputs() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        assert_eq!(d.idle(), Idle::Unconfirmed);
        let send = AgentCommand::Send {
            text: "hi".into(),
            mode: SendMode::Auto,
            origin: demi_protocol::meta::Origin::Human,
        };
        for line in d.encode(&send).unwrap().lines {
            d.decode_input(line.as_bytes(), Timestamp(1));
        }
        assert_eq!(d.idle(), Idle::AwaitingReceipts);
        assert!(d.is_busy());

        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let probe = d.encode(&AgentCommand::GetState).unwrap().lines.remove(0);
        d.decode_input(probe.as_bytes(), Timestamp(1));
        let reply = r#"{"type":"response","id":"d1","command":"get_state","success":true,"data":{"isStreaming":false}}"#;
        let out = d.decode(reply.as_bytes(), Timestamp(2));
        assert!(matches!(out.first(), Some(Output::Probed)));
        assert!(matches!(
            out.get(1),
            Some(Output::Control {
                result: Ok(ControlResponse::SessionState { .. }),
                ..
            })
        ));
        assert_eq!(d.idle(), Idle::Confirmed);

        let mut queued = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let probe = queued
            .encode(&AgentCommand::GetState)
            .unwrap()
            .lines
            .remove(0);
        queued.decode_input(probe.as_bytes(), Timestamp(1));
        let reply = r#"{"type":"response","id":"d1","command":"get_state","success":true,"data":{"isStreaming":false,"pendingMessageCount":1}}"#;
        assert!(matches!(
            &queued.decode(reply.as_bytes(), Timestamp(2))[..],
            [
                Output::Probed,
                Output::Control {
                    result: Ok(ControlResponse::SessionState { .. }),
                    ..
                }
            ]
        ));
        assert_eq!(
            queued.idle(),
            Idle::Unconfirmed,
            "a queued follow-up must block auto-park"
        );

        let cleared = r#"{"type":"response","id":"d9","command":"clear_queue","success":true,"data":{"steering":["s1"],"followUp":["f1","f2"]}}"#;
        assert_eq!(
            d.decode(cleared.as_bytes(), Timestamp(2)),
            [Output::QueueCleared {
                owner: vec!["s1".into(), "f1".into(), "f2".into()],
                others: Vec::new(),
            }]
        );

        // What an agent or the director queued never goes to the owner; the
        // same text in the other queue stays the owner's.
        use demi_protocol::daemon::SendMode;
        for (text, origin, mode) in [
            ("from w", Origin::Agent, SendMode::FollowUp),
            ("same", Origin::Agent, SendMode::FollowUp),
            ("same", Origin::Human, SendMode::Steer),
            ("mine", Origin::Human, SendMode::FollowUp),
        ] {
            let send = d
                .encode(&AgentCommand::Send {
                    text: text.into(),
                    mode,
                    origin,
                })
                .unwrap();
            d.decode_input(send.lines[0].as_bytes(), Timestamp(2));
            let id = serde_json::from_str::<Value>(&send.lines[0]).unwrap()["id"].clone();
            let queued = serde_json::json!({"type":"response","id":id,"command":"prompt","success":true,"data":{"disposition":"queued"}});
            d.decode(queued.to_string().as_bytes(), Timestamp(2));
        }
        let cleared = r#"{"type":"response","id":"d10","command":"clear_queue","success":true,"data":{"steering":["same"],"followUp":["from w","same","mine"]}}"#;
        assert_eq!(
            d.decode(cleared.as_bytes(), Timestamp(2)).last(),
            Some(&Output::QueueCleared {
                owner: vec!["same".into(), "mine".into()],
                others: vec![
                    ClearedMessage {
                        text: "from w".into(),
                        follow_up: true,
                        origin: Origin::Agent,
                    },
                    ClearedMessage {
                        text: "same".into(),
                        follow_up: true,
                        origin: Origin::Agent,
                    },
                ],
            })
        );

        let request = d.encode(&AgentCommand::Hydrate { since: None }).unwrap();
        d.decode_input(request.lines[0].as_bytes(), Timestamp(2));
        let refused = r#"{"type":"response","id":"d2","command":"get_entries","success":false,"error":"Entry not found: x"}"#;
        assert_eq!(
            d.decode(refused.as_bytes(), Timestamp(3)).last(),
            Some(&Output::Hydrated(Err("Entry not found: x".into())))
        );
    }
}
