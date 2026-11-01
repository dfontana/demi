//! Launching and driving `pi --mode rpc` (REFERENCE › Pi RPC).

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use demi_protocol::acp::{Notice, NoticeSeverity, SessionUpdate};
use demi_protocol::agent::{HarnessId, McpSel, SessionRef};
use demi_protocol::control::{AgentCommand as CommandInfo, CompactResult, ModelInfo, SessionStats};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::{AgentId, Timestamp};
use demi_protocol::meta::Origin;

use super::{Decoded, PiCodec, commands, entry_tail, hydrate_entries};
use crate::command::AgentCommand;
use crate::driver::{
    ControlResponse, Driver, EncodedCommand, Harness, Idle, Launch, Output, PromptDisposition,
};

/// Native tools registered by the embedded Demi Pi extension.
pub const DEMI_BRIDGE_TOOL_NAMES: [&str; 8] = [
    "dispatch", "send", "agents", "stop", "wait", "result", "inbox", "answer",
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

static PROMPT_TEMP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Pi 1.4's process-level trust override from `--approve`/`-a` or
/// `--no-approve`/`-na` in the configured command prefix. Pi's parser assigns
/// the override for each occurrence, so the last one wins. `argv[0]` is the
/// program and is not inspected.
fn command_trust_override(command: &[String]) -> Option<bool> {
    command
        .iter()
        .skip(1)
        .filter_map(|arg| match arg.as_str() {
            "--approve" | "-a" => Some(true),
            "--no-approve" | "-na" => Some(false),
            _ => None,
        })
        .next_back()
}

fn install_append_system_prompt(
    data: &Path,
    launch: &Launch<'_>,
    trust_override: Option<bool>,
) -> Result<PathBuf, String> {
    let mut sections = Vec::new();
    if let Some(owner) = discovered_owner_addendum(launch.agent_dir, launch.cwd, trust_override)?
        && !owner.trim().is_empty()
    {
        sections.push(owner);
    }
    sections.extend(
        launch
            .system_prompt_addenda
            .iter()
            .filter(|section| !section.trim().is_empty())
            .cloned(),
    );
    let contents = sections.join("\n\n");
    let mut digest = Sha256::new();
    digest.update(b"demi-pi-append-system-v1\0");
    digest.update(contents.as_bytes());
    let hash = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let directory = data.join("pi-system-prompts");
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Pi prompt directory {}: {error}", directory.display()))?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|error| {
        format!(
            "protect Pi prompt directory {}: {error}",
            directory.display()
        )
    })?;
    let path = directory.join(format!("{hash}.md"));
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if !metadata.file_type().is_file() {
                return Err(format!(
                    "Pi prompt file {} is not a regular file",
                    path.display()
                ));
            }
            let existing = fs::read(&path)
                .map_err(|error| format!("read Pi prompt file {}: {error}", path.display()))?;
            if existing != contents.as_bytes() {
                return Err(format!(
                    "Pi prompt file {} has unexpected contents",
                    path.display()
                ));
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .map_err(|error| format!("protect Pi prompt file {}: {error}", path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write_prompt_atomically(&directory, &path, contents.as_bytes())?;
        }
        Err(error) => {
            return Err(format!(
                "inspect Pi prompt file {}: {error}",
                path.display()
            ));
        }
    }
    Ok(path)
}

fn write_prompt_atomically(
    directory: &Path,
    destination: &Path,
    contents: &[u8],
) -> Result<(), String> {
    let temp = directory.join(format!(
        ".prompt.{}.{}.tmp",
        std::process::id(),
        PROMPT_TEMP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let write_result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|error| format!("create Pi prompt file {}: {error}", temp.display()))?;
        file.write_all(contents)
            .map_err(|error| format!("write Pi prompt file {}: {error}", temp.display()))?;
        file.sync_all()
            .map_err(|error| format!("flush Pi prompt file {}: {error}", temp.display()))?;
        drop(file);
        fs::rename(&temp, destination)
            .map_err(|error| format!("install Pi prompt file {}: {error}", destination.display()))
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result
}

/// Pi 1.4.0 prefers a trusted project APPEND_SYSTEM.md, otherwise the user's
/// agent-directory file. Supplying the CLI flag suppresses Pi's own discovery,
/// so the selected file is read here before the profile addenda are composed.
/// An explicit command-line trust override applies first, as in Pi.
fn discovered_owner_addendum(
    agent_dir: &Path,
    cwd: &Path,
    trust_override: Option<bool>,
) -> Result<Option<String>, String> {
    let project = cwd.join(".pi/APPEND_SYSTEM.md");
    if exists(&project)?
        && match trust_override {
            Some(decision) => decision,
            None => project_is_trusted(agent_dir, cwd)?,
        }
    {
        return read_prompt_source(&project).map(Some);
    }
    let global = agent_dir.join("APPEND_SYSTEM.md");
    if exists(&global)? {
        return read_prompt_source(&global).map(Some);
    }
    Ok(None)
}

fn exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "inspect Pi prompt source {}: {error}",
            path.display()
        )),
    }
}

fn read_prompt_source(path: &Path) -> Result<String, String> {
    fs::read_to_string(path)
        .map_err(|error| format!("read Pi prompt source {}: {error}", path.display()))
}

/// Mirrors the persisted/default part of Pi 1.4's project-trust selection.
/// Trust extensions can override the decision and are not introspected here.
fn project_is_trusted(agent_dir: &Path, cwd: &Path) -> Result<bool, String> {
    let cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    let trust_path = agent_dir.join("trust.json");
    let trust = match fs::read_to_string(&trust_path) {
        Ok(text) => {
            let value: Value = serde_json::from_str(&text).map_err(|error| {
                format!("read Pi trust store {}: {error}", trust_path.display())
            })?;
            value.as_object().cloned().ok_or_else(|| {
                format!(
                    "Pi trust store {} must contain an object",
                    trust_path.display()
                )
            })?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(error) => {
            return Err(format!(
                "read Pi trust store {}: {error}",
                trust_path.display()
            ));
        }
    };
    let mut path = Some(cwd.as_path());
    while let Some(current) = path {
        if let Some(value) = trust.get(current.to_string_lossy().as_ref()) {
            match value {
                Value::Bool(decision) => return Ok(*decision),
                Value::Null => {}
                _ => {
                    return Err(format!(
                        "Pi trust store {} has an invalid value for {}",
                        trust_path.display(),
                        current.display()
                    ));
                }
            }
        }
        path = current.parent();
    }
    let settings_path = agent_dir.join("settings.json");
    let default = match fs::read_to_string(&settings_path) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| value["defaultProjectTrust"].as_str().map(str::to_owned)),
        Err(_) => None,
    };
    Ok(default.as_deref() == Some("always"))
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
        let append_prompt =
            install_append_system_prompt(&self.data, l, command_trust_override(&self.command))?;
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
        match l.mcp {
            Some(McpSel::Names(names)) => argv.extend(["--mcp".into(), names.join(",")]),
            Some(McpSel::None) => argv.extend(["--mcp".into(), String::new()]),
            Some(McpSel::Inherit) | None => {}
        }
        argv.extend([
            "--append-system-prompt".into(),
            append_prompt.to_string_lossy().into_owned(),
        ]);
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
        for d in self.codec.decode(line, at) {
            match d {
                Decoded::Event(e) => out.push(Output::Event(e)),
                Decoded::Settled(s) => out.push(Output::Settled(s)),
                // A queued prompt is accepted only once Pi consumes it.
                Decoded::Consumed(id) => out.push(Output::Accepted { id, result: Ok(()) }),
                Decoded::Cleared { id, text, origin } => {
                    if origin == Some(Origin::Demi) {
                        internal.push(text);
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
                    let texts = ["steering", "followUp"]
                        .iter()
                        .flat_map(|k| r.data[*k].as_array().cloned().unwrap_or_default())
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .filter(|text| {
                            let i = internal.iter().position(|t| t == text);
                            i.map(|i| internal.remove(i)).is_none()
                        })
                        .collect();
                    out.push(Output::QueueCleared(texts));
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

    fn harness(dir: &Path) -> PiHarness {
        PiHarness {
            command: vec!["pi".into()],
            data: dir.join("data"),
        }
    }

    #[test]
    fn argv_keeps_the_session_and_system_addenda_on_every_launch() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        let agent = AgentId::from("a");
        let session = h.new_session(&agent);
        let agent_dir = dir.path().join("pi-agent");
        let cwd = dir.path().join("cwd");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(agent_dir.join("APPEND_SYSTEM.md"), "Owner instructions").unwrap();
        let addenda = vec!["Profile instructions".to_owned()];
        let launch = |headless, tools, mcp| Launch {
            agent: &agent,
            session: &session,
            model: Some("provider/model"),
            thinking: Some("high"),
            tools,
            mcp,
            agent_dir: &agent_dir,
            cwd: &cwd,
            system_prompt_addenda: &addenda,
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
                "read,edit,dispatch,send,agents,stop,wait,result,inbox,answer",
            ]
        }));
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--mcp", "linear,github"])
        );
        let prompt_path = argv
            .windows(2)
            .find(|pair| pair[0] == "--append-system-prompt")
            .map(|pair| PathBuf::from(&pair[1]))
            .expect("every Pi launch receives a composed addendum");
        assert_eq!(
            std::fs::read_to_string(prompt_path).unwrap(),
            "Owner instructions\n\nProfile instructions"
        );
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
        assert!(attached.iter().any(|arg| arg == "--append-system-prompt"));
        let attached_allowlist = h
            .argv(&launch(false, Some("read"), Some(&named_mcp)))
            .unwrap();
        assert!(attached_allowlist.windows(2).any(|pair| {
            pair == [
                "--tools",
                "read,dispatch,send,agents,stop,wait,result,inbox,answer",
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
    fn project_append_system_is_used_only_for_a_persistently_trusted_project() {
        let dir = tempfile::tempdir().unwrap();
        let agent_dir = dir.path().join("pi-agent");
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(cwd.join(".pi")).unwrap();
        std::fs::write(agent_dir.join("APPEND_SYSTEM.md"), "Owner instructions").unwrap();
        std::fs::write(cwd.join(".pi/APPEND_SYSTEM.md"), "Project instructions").unwrap();
        let canonical_cwd = std::fs::canonicalize(&cwd).unwrap();
        let trust_key = canonical_cwd.to_string_lossy().into_owned();
        let mut trust = serde_json::Map::new();
        trust.insert(trust_key.clone(), serde_json::json!(true));
        std::fs::write(
            agent_dir.join("trust.json"),
            serde_json::Value::Object(trust.clone()).to_string(),
        )
        .unwrap();
        assert_eq!(
            discovered_owner_addendum(&agent_dir, &cwd, None)
                .unwrap()
                .as_deref(),
            Some("Project instructions")
        );
        trust.insert(trust_key, serde_json::json!(false));
        std::fs::write(
            agent_dir.join("trust.json"),
            serde_json::Value::Object(trust).to_string(),
        )
        .unwrap();
        assert_eq!(
            discovered_owner_addendum(&agent_dir, &cwd, None)
                .unwrap()
                .as_deref(),
            Some("Owner instructions")
        );
    }

    /// Pi applies `--approve`/`--no-approve` (and `-a`/`-na`) from its argv
    /// before saved trust; the composed addendum must follow the same choice.
    #[test]
    fn command_trust_flags_override_saved_trust_for_the_append_system_choice() {
        let dir = tempfile::tempdir().unwrap();
        let agent_dir = dir.path().join("pi-agent");
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(cwd.join(".pi")).unwrap();
        std::fs::write(agent_dir.join("APPEND_SYSTEM.md"), "Owner append").unwrap();
        std::fs::write(cwd.join(".pi/APPEND_SYSTEM.md"), "Project append").unwrap();
        let trust_key = std::fs::canonicalize(&cwd)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let save_trust = |decision: bool| {
            let mut trust = serde_json::Map::new();
            trust.insert(trust_key.clone(), serde_json::json!(decision));
            std::fs::write(
                agent_dir.join("trust.json"),
                serde_json::Value::Object(trust).to_string(),
            )
            .unwrap();
        };
        let agent = AgentId::from("a");
        let addenda: Vec<String> = Vec::new();
        let composed = |command: &[&str]| {
            let h = PiHarness {
                command: command.iter().map(|arg| (*arg).to_owned()).collect(),
                data: dir.path().join("data"),
            };
            let session = h.new_session(&agent);
            let argv = h
                .argv(&Launch {
                    agent: &agent,
                    session: &session,
                    model: None,
                    thinking: None,
                    tools: None,
                    mcp: None,
                    agent_dir: &agent_dir,
                    cwd: &cwd,
                    system_prompt_addenda: &addenda,
                    headless: true,
                })
                .unwrap();
            assert_eq!(argv[..command.len()], *command, "prefix is preserved");
            let path = argv
                .windows(2)
                .find(|pair| pair[0] == "--append-system-prompt")
                .map(|pair| PathBuf::from(&pair[1]))
                .unwrap();
            std::fs::read_to_string(path).unwrap()
        };

        save_trust(true);
        assert_eq!(composed(&["pi"]), "Project append");
        assert_eq!(composed(&["pi", "--no-approve"]), "Owner append");
        assert_eq!(composed(&["pi", "-na"]), "Owner append");
        assert_eq!(
            composed(&["pi", "--no-approve", "--approve"]),
            "Project append",
            "the last override wins, as in Pi's parser"
        );

        save_trust(false);
        assert_eq!(composed(&["pi"]), "Owner append");
        assert_eq!(composed(&["pi", "--approve"]), "Project append");
        assert_eq!(composed(&["pi", "-a"]), "Project append");
        assert_eq!(
            composed(&["pi", "--approve", "-na"]),
            "Owner append",
            "the last override wins, as in Pi's parser"
        );
        // argv[0] is the program, never a flag.
        assert_eq!(command_trust_override(&["--approve".into()]), None);
    }

    #[test]
    fn plain_tool_allowlists_get_bridge_names_but_modifiers_stay_unchanged() {
        assert_eq!(
            tools_with_bridge("read, edit, dispatch"),
            "read,edit,dispatch,send,agents,stop,wait,result,inbox,answer"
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
            [Output::QueueCleared(vec![
                "s1".into(),
                "f1".into(),
                "f2".into()
            ])]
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
