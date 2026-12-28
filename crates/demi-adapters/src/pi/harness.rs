//! Launching and driving `pi --mode rpc`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use demi_protocol::agent::{ContextUsage, HarnessId, McpSel, Role, SessionRef, UsageSnapshot};
use demi_protocol::control::{AgentCommand, CompactResult, ModelInfo, SessionStats};
use demi_protocol::ids::{AgentId, Timestamp};

use super::{PiCodec, commands, entry_tail, wire};
use crate::driver::{ControlResponse, Driver, Harness, Launch, Output};
use crate::tools::{DEMI_BRIDGE_TOOL_NAMES, DIRECTOR_BRIDGE_TOOL_NAMES};

const LAUNCH_THINKING_LEVELS: &[&str] =
    &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Validate Pi's exact, case-sensitive launch thinking levels. Pure policy:
/// config validation needs neither a configured command nor a live process.
pub fn validate_thinking(level: &str) -> Result<(), String> {
    if LAUNCH_THINKING_LEVELS.contains(&level) {
        Ok(())
    } else {
        Err(format!("unsupported Pi thinking level `{level}`"))
    }
}

/// Reject only mixed plain/modifier Pi `--tools` lists. Empty entries and
/// unknown names are left to Pi; validation never rewrites the selection.
pub fn validate_tools(value: &str) -> Result<(), String> {
    let names = tool_names(value);
    if names.iter().any(|n| is_modifier(n)) && !names.iter().all(|n| is_modifier(n)) {
        return Err("Pi --tools cannot mix a plain allowlist with +name/-name modifiers".into());
    }
    Ok(())
}

fn tool_names(list: &str) -> Vec<&str> {
    list.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect()
}

fn is_modifier(name: &str) -> bool {
    name.starts_with('+') || name.starts_with('-')
}

/// Add Demi's tools to a plain allowlist. Pi modifiers are a different CLI
/// mode, so preserve any modifier list unchanged (including invalid mixtures).
fn tools_with_bridge(tools: &str, role: Role) -> String {
    let names = tool_names(tools);
    if names.iter().any(|n| is_modifier(n)) {
        return tools.to_owned();
    }

    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for name in names.into_iter().chain(DEMI_BRIDGE_TOOL_NAMES).chain(
        DIRECTOR_BRIDGE_TOOL_NAMES
            .into_iter()
            .filter(|_| role == Role::Director),
    ) {
        if seen.insert(name) {
            result.push(name);
        }
    }
    result.join(",")
}

/// Recognize the unambiguous session selection emitted by our RPC launcher.
pub fn matches_headless_session(argv: &[String], session: &Path) -> bool {
    let Some(file) = session.to_str() else {
        return false;
    };
    let Some(dir) = session.parent().and_then(Path::to_str) else {
        return false;
    };
    session.is_absolute()
        && !argv.iter().skip(1).any(|arg| {
            matches!(
                arg.split('=').next(),
                Some("--no-session" | "--fork" | "--session-id")
            )
        })
        && ["--mode", "--session", "--session-dir"].iter().all(|flag| {
            argv.iter()
                .filter(|arg| arg.split('=').next() == Some(flag))
                .count()
                == 1
        })
        && argv
            .windows(6)
            .skip(1)
            .any(|args| args == ["--mode", "rpc", "--session", file, "--session-dir", dir])
}

#[derive(Debug, Clone)]
pub struct PiHarness {
    /// The Pi command; Demi appends `--mode rpc --session …`.
    pub command: Vec<String>,
    /// Holds `pi-sessions/<agent>/`.
    pub data: PathBuf,
}

/// `DEMI_PI_COMMAND` (a JSON string array) overrides `pi`.
pub fn pi_command(scope: demi_protocol::env::CommandEnv) -> Result<Vec<String>, String> {
    demi_protocol::env::command_override("DEMI_PI_COMMAND", "pi", scope)
}

impl PiHarness {
    pub fn from_env(data: &Path) -> Result<Self, String> {
        Ok(PiHarness {
            command: pi_command(demi_protocol::env::CommandEnv::Daemon)?,
            data: data.to_owned(),
        })
    }

    /// Pi's `--session-dir` for one agent; never deleted automatically.
    pub(crate) fn session_dir(&self, agent: &AgentId) -> PathBuf {
        self.data.join("pi-sessions").join(&agent.0)
    }

    fn validate_project_session_command(&self) -> Result<(), String> {
        if !demi_protocol::env::has_command_program(&self.command) {
            return Err("a new project needs a configured Pi executable".into());
        }
        self.validate_conversation_launch()?;
        for (i, arg) in self.command.iter().enumerate().skip(1) {
            let option = arg.split_once('=').map_or(arg.as_str(), |(opt, _)| opt);
            let missing_mcp_value = arg == "--mcp"
                && self
                    .command
                    .get(i + 1)
                    .is_none_or(|value| value.starts_with(['-', '@']));
            if matches!(option, "-p" | "--print" | "--export" | "-r" | "-c")
                || option.starts_with('@')
                || missing_mcp_value
            {
                return Err(format!(
                    "the configured Pi launch option {option} conflicts with starting an independent project session"
                ));
            }
        }
        Ok(())
    }
}

impl Harness for PiHarness {
    fn direct_pi(&self) -> bool {
        self.command == ["pi"]
    }
    fn supports_lightweight(&self) -> bool {
        self.validate_project_session_command().is_ok()
    }
    fn validate_project_launch_options(&self) -> Result<(), String> {
        self.validate_project_session_command()?;
        // In particular, Pi binds --api-key to the resolved provider. Never
        // pair a new selection with an inline credential or a fixed override.
        if self.command.iter().skip(1).any(|arg| {
            matches!(
                arg.split('=').next(),
                Some("--api-key" | "--provider" | "--model" | "--thinking")
            )
        }) {
            return Err("the configured Pi launcher fixes credentials or model/thinking; project launch overrides are unavailable".into());
        }
        Ok(())
    }
    fn validate_project_mcp(&self) -> Result<(), String> {
        self.validate_project_session_command()?;
        if let Some(option) = self.command.iter().skip(1).find_map(|arg| {
            let option = arg
                .split_once('=')
                .map_or(arg.as_str(), |(option, _)| option);
            matches!(
                option,
                "--agent-dir" | "--mcp" | "--no-mcp" | "--no-extensions" | "-ne"
            )
            .then_some(option)
        }) {
            return Err(format!(
                "the configured Pi launch option {option} conflicts with project MCP selection"
            ));
        }
        Ok(())
    }
    fn launch_thinking_levels(&self) -> &'static [&'static str] {
        LAUNCH_THINKING_LEVELS
    }
    fn validate_thinking(&self, level: &str) -> Result<(), String> {
        validate_thinking(level)
    }

    fn validate_tools(&self, tools: &str) -> Result<(), String> {
        validate_tools(tools)
    }

    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }

    fn validate_conversation_launch(&self) -> Result<(), String> {
        if self.command.iter().skip(1).any(|arg| {
            matches!(
                arg.split('=').next(),
                Some(
                    "--" | "--mode"
                        | "--session"
                        | "--session-dir"
                        | "--session-id"
                        | "--no-session"
                        | "--fork"
                        | "--resume"
                        | "--continue"
                )
            )
        }) {
            return Err("the configured Pi command overrides Demi’s session selection".into());
        }
        Ok(())
    }

    fn new_session(&self, agent: &AgentId) -> SessionRef {
        SessionRef::Pi {
            session_file: self.session_dir(agent).join(format!("{agent}.jsonl")),
        }
    }

    /// The same flags for every Pi launch Demi makes, headless or attached.
    fn argv(&self, l: &Launch) -> Result<Vec<String>, String> {
        if l.private_cwd {
            self.validate_project_session_command()?;
        }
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
        // Private daemon state is not a project resources root, even if Pi
        // would trust an ancestor or has defaultProjectTrust set to always.
        // Do not add a conflicting flag when the owner explicitly chose.
        if l.private_cwd
            && !self
                .command
                .iter()
                .skip(1)
                .any(|arg| matches!(arg.as_str(), "--approve" | "-a" | "--no-approve" | "-na"))
        {
            argv.push("--no-approve".into());
        }
        if let Some(m) = l.model {
            argv.extend(["--model".into(), m.into()]);
        }
        if let Some(t) = l.thinking {
            argv.extend(["--thinking".into(), t.into()]);
        }
        if let Some(tools) = l.tools {
            argv.extend(["--tools".into(), tools_with_bridge(tools, l.role)]);
        }
        // `--tools -name` only removes Pi's built-in tools; `--exclude-tools`
        // also removes extension tools (Pi 1.4.0).
        if !l.exclude_tools.is_empty() {
            argv.extend(["--exclude-tools".into(), l.exclude_tools.join(",")]);
        }
        let has_flag = |flag: &str| self.command.iter().skip(1).any(|arg| arg == flag);
        let no_extensions = has_flag("--no-extensions") || has_flag("-ne");
        // Pi takes the last occurrence of a legacy extension flag. Preserve
        // an explicitly empty selection, including a list of only separators.
        let configured_mcp = self
            .command
            .iter()
            .enumerate()
            .skip(1)
            .rev()
            .find_map(|(i, arg)| {
                if arg == "--mcp" {
                    self.command.get(i + 1).map(String::as_str)
                } else {
                    arg.strip_prefix("--mcp=")
                }
            })
            .map(|value| !tool_names(value).is_empty());
        match l.mcp {
            Some(McpSel::None) => {
                if !has_flag("--no-mcp") {
                    argv.push("--no-mcp".into());
                }
                // The legacy extension consumes an empty snapshot (supplied
                // by the launcher). Only a configured positive CLI selection
                // outranks that snapshot and needs an explicit empty override.
                // Stock Pi does not declare --mcp, so never add it by default.
                if !no_extensions && configured_mcp == Some(true) {
                    argv.extend(["--mcp".into(), String::new()]);
                }
            }
            Some(McpSel::Names(names)) if !no_extensions && configured_mcp != Some(false) => {
                argv.extend(["--mcp".into(), names.join(",")]);
            }
            Some(McpSel::Inherit | McpSel::Names(_)) | None => {}
        }
        Ok(argv)
    }

    fn driver(&self, agent: AgentId, launch: u32, cwd: PathBuf) -> Box<dyn Driver> {
        let session_id = agent.0.clone();
        Box::new(PiCodec::new(agent, launch, session_id, cwd))
    }

    fn builtin_commands(&self) -> Vec<AgentCommand> {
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

/// Pi's compaction reply; every field is optional, unknown fields ignored.
#[derive(Debug, Deserialize)]
// Named as the protocol type, so decode errors read the same.
#[serde(expecting = "struct CompactResult", rename_all = "camelCase")]
struct PiCompactResult {
    #[serde(default)]
    tokens_before: Option<u64>,
    #[serde(default)]
    estimated_tokens_after: Option<u64>,
}

impl From<PiCompactResult> for CompactResult {
    fn from(result: PiCompactResult) -> Self {
        Self {
            tokens_before: result.tokens_before,
            estimated_tokens_after: result.estimated_tokens_after,
        }
    }
}

fn decode_compact_result(data: &Value) -> Result<CompactResult, String> {
    PiCompactResult::deserialize(data)
        .map(Into::into)
        .map_err(|error| error.to_string())
}

/// Pi's session statistics; every field is optional, unknown fields ignored.
/// They answer `/session` ([`SessionStats`]) and feed the usage the codec
/// emits for every `get_session_stats` response ([`PiSessionStats::usage`]).
/// The two protocol types stay separate: `UsageSnapshot` has required
/// counters, the model and a timestamp, and both shapes are on the wire.
#[derive(Debug, Default, Deserialize)]
// Named as the protocol type, so decode errors read the same.
#[serde(expecting = "struct SessionStats", rename_all = "camelCase")]
pub(super) struct PiSessionStats {
    #[serde(default)]
    total_messages: Option<u64>,
    #[serde(default)]
    tokens: Option<PiSessionTokens>,
    #[serde(default)]
    cost: Option<f64>,
    #[serde(default)]
    context_usage: Option<PiSessionContext>,
}

#[derive(Debug, Default, Deserialize)]
// Named as the protocol type, so decode errors read the same.
#[serde(expecting = "struct SessionTokens", rename_all = "camelCase")]
struct PiSessionTokens {
    #[serde(default)]
    input: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
    #[serde(default)]
    cache_read: Option<u64>,
    #[serde(default)]
    cache_write: Option<u64>,
    #[serde(default)]
    total: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
// Named as the protocol type, so decode errors read the same.
#[serde(expecting = "struct SessionContext", rename_all = "camelCase")]
struct PiSessionContext {
    #[serde(default)]
    tokens: Option<u64>,
    #[serde(default)]
    context_window: Option<u64>,
    #[serde(default)]
    percent: Option<f64>,
}

impl PiSessionStats {
    /// The cumulative usage these stats report; absent counters are zero.
    pub(super) fn usage(&self, model: Option<String>, at: Timestamp) -> UsageSnapshot {
        let tokens = self.tokens.as_ref();
        let count =
            |field: fn(&PiSessionTokens) -> Option<u64>| tokens.and_then(field).unwrap_or(0);
        UsageSnapshot {
            input: count(|t| t.input),
            output: count(|t| t.output),
            cache_read: count(|t| t.cache_read),
            cache_write: count(|t| t.cache_write),
            cost_usd: self.cost,
            // Pi's percent is already in percent units.
            context: self.context_usage.as_ref().and_then(|c| {
                c.context_window.map(|window| ContextUsage {
                    used: c.tokens,
                    window,
                    percent: c.percent.map(|p| p as f32),
                })
            }),
            model,
            at,
        }
    }
}

impl From<PiSessionStats> for SessionStats {
    fn from(stats: PiSessionStats) -> Self {
        Self {
            total_messages: stats.total_messages,
            tokens: stats
                .tokens
                .map(|tokens| demi_protocol::control::SessionTokens {
                    total: tokens.total,
                }),
            cost: stats.cost,
            context_usage: stats.context_usage.map(|context| {
                demi_protocol::control::SessionContext {
                    percent: context.percent,
                }
            }),
        }
    }
}

fn decode_session_stats(data: &Value) -> Result<SessionStats, String> {
    PiSessionStats::deserialize(data)
        .map(Into::into)
        .map_err(|error| error.to_string())
}

pub(super) fn control_response(response: &super::PiResponse) -> Option<Output> {
    let request_id = response.id.clone()?;
    let result = if !response.success {
        Err(response
            .error
            .clone()
            .unwrap_or_else(|| format!("Pi refused {}", response.command)))
    } else {
        match response.command.as_str() {
            wire::PROMPT => Ok(ControlResponse::Prompt {
                handled: response.data["disposition"].as_str() == Some("handled"),
                started: response.data["disposition"].as_str() == Some("started"),
            }),
            wire::GET_COMMANDS => Ok(ControlResponse::Commands(commands::discover_commands(
                &response.data,
            ))),
            wire::GET_AVAILABLE_MODELS => parse_models(&response.data).map(ControlResponse::Models),
            wire::GET_AVAILABLE_THINKING_LEVELS => response.data["levels"]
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
            wire::COMPACT => decode_compact_result(&response.data)
                .map(ControlResponse::Compact)
                .map_err(|e| format!("decode Pi compact response: {e}")),
            wire::SET_MODEL => model_info(&response.data)
                .map(ControlResponse::ModelChanged)
                .ok_or_else(|| "Pi omitted the selected model".to_owned()),
            wire::SET_THINKING_LEVEL => Ok(ControlResponse::ThinkingChanged),
            wire::GET_STATE => Ok(ControlResponse::SessionState {
                model: response.data["model"]
                    .as_object()
                    .and_then(|_| model_info(&response.data["model"]))
                    // Demi's selection format splits at the first slash.
                    // A slash in a raw provider would collide with a valid
                    // nested model ID and cannot confirm that selection.
                    .filter(|model| {
                        !model.provider.is_empty()
                            && !model.provider.contains('/')
                            && !model.id.is_empty()
                    })
                    .map(|model| format!("{}/{}", model.provider, model.id)),
                thinking: response.data["thinkingLevel"].as_str().map(str::to_owned),
                session_name: response.data["sessionName"].as_str().map(str::to_owned),
                session_file: response.data["sessionFile"].as_str().map(PathBuf::from),
                quiescent: response.data["isStreaming"].as_bool() == Some(false)
                    && response.data["isCompacting"].as_bool() == Some(false)
                    && response.data["pendingMessageCount"].as_u64() == Some(0),
            }),
            wire::GET_SESSION_STATS => decode_session_stats(&response.data)
                .map(ControlResponse::SessionStats)
                .map_err(|e| format!("decode Pi session stats: {e}")),
            wire::SET_SESSION_NAME => Ok(ControlResponse::SessionNamed),
            wire::EXPORT_HTML => response.data["path"]
                .as_str()
                .map(|path| ControlResponse::Exported(path.to_owned()))
                .ok_or_else(|| "Pi omitted the exported path".to_owned()),
            wire::GET_LAST_ASSISTANT_TEXT => Ok(ControlResponse::AssistantText(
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{HarnessCommand, SendMode};
    use crate::driver::Idle;
    use demi_protocol::acp::{Notice, NoticeSeverity, SessionUpdate};
    use demi_protocol::control::{CommandAction, CommandSource};
    use demi_protocol::event::{AgentEvent, QueuedMessage};
    use demi_protocol::meta::Origin;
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
        let probe = driver.encode(&HarnessCommand::GetState).unwrap();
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
    fn thinking_validation_is_exact_case_sensitive_and_process_independent() {
        let dir = tempfile::tempdir().unwrap();
        // An unusable command and absent data directory cannot affect policy.
        let h = PiHarness {
            command: Vec::new(),
            data: dir.path().join("absent"),
        };
        let h: &dyn Harness = &h;
        for level in ["off", "xhigh"] {
            assert_eq!(validate_thinking(level), Ok(()), "{level:?}");
            assert_eq!(h.validate_thinking(level), Ok(()), "{level:?}");
        }
        for level in ["turbo", "Off", "high "] {
            let expected = Err(format!("unsupported Pi thinking level `{level}`"));
            assert_eq!(validate_thinking(level), expected, "{level:?}");
            assert_eq!(h.validate_thinking(level), expected, "{level:?}");
        }
        assert!(!dir.path().join("absent").exists());
    }

    #[test]
    fn tool_validation_rejects_only_mixed_plain_and_modifier_selections() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        let h: &dyn Harness = &h;
        for tools in ["", " read, , edit, ", "+codemode,-write", "read+edit"] {
            assert_eq!(validate_tools(tools), Ok(()), "{tools:?}");
            assert_eq!(h.validate_tools(tools), Ok(()), "{tools:?}");
        }
        for tools in ["read,+codemode", "-write,read"] {
            let expected =
                Err("Pi --tools cannot mix a plain allowlist with +name/-name modifiers".into());
            assert_eq!(validate_tools(tools), expected, "{tools:?}");
            assert_eq!(h.validate_tools(tools), expected, "{tools:?}");
        }
        assert!(!dir.path().join("data").exists());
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
            role: Role::Director,
            session: &session,
            model: None,
            thinking: None,
            tools: None,
            exclude_tools,
            mcp: None,
            private_cwd: false,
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
    fn regular_pi_worker_keeps_loadout_and_trust_flags_in_both_modes() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(dir.path());
        h.command
            .extend(["--extension=/tmp/extra.ts".into(), "--no-approve".into()]);
        let agent = AgentId::from("lead");
        let session = h.new_session(&agent);
        let names = McpSel::Names(vec!["configured".into()]);
        let tools = tools_with_bridge("bash,write,codemode", Role::Worker);
        for headless in [true, false] {
            let argv = h
                .argv(&Launch {
                    agent: &agent,
                    role: Role::Worker,
                    session: &session,
                    model: Some("configured/model"),
                    thinking: Some("high"),
                    tools: Some("bash,write,codemode"),
                    exclude_tools: &["owner-denied-tool".into()],
                    mcp: Some(&names),
                    private_cwd: true,
                    headless,
                })
                .unwrap();
            assert!(argv.starts_with(&h.command));
            for flag in [
                "--approve",
                "--no-approve",
                "--no-skills",
                "--no-prompt-templates",
                "--no-themes",
                "--no-context-files",
            ] {
                assert!(
                    !argv[h.command.len()..].iter().any(|arg| arg == flag),
                    "{argv:?}"
                );
            }
            for pair in [
                ["--tools", tools.as_str()],
                ["--exclude-tools", "owner-denied-tool"],
                ["--mcp", "configured"],
                ["--model", "configured/model"],
                ["--thinking", "high"],
            ] {
                assert!(argv.windows(2).any(|args| args == pair), "{argv:?}");
            }
            assert_eq!(
                argv.windows(2).any(|args| args == ["--mode", "rpc"]),
                headless
            );
        }
    }

    #[test]
    fn private_cwd_needs_one_trust_decision_and_compatible_session_in_both_modes() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        let agent = AgentId::from("worker");
        let session = h.new_session(&agent);
        let trust_flags = |argv: &[String]| {
            argv.iter()
                .filter(|arg| matches!(arg.as_str(), "--approve" | "-a" | "--no-approve" | "-na"))
                .cloned()
                .collect::<Vec<_>>()
        };
        for headless in [true, false] {
            let launch = Launch {
                agent: &agent,
                role: Role::Worker,
                session: &session,
                model: None,
                thinking: None,
                tools: None,
                exclude_tools: &[],
                mcp: None,
                private_cwd: true,
                headless,
            };
            assert_eq!(trust_flags(&h.argv(&launch).unwrap()), ["--no-approve"]);
            for explicit in ["--approve", "-a", "--no-approve", "-na"] {
                let mut configured = h.clone();
                configured.command.push(explicit.into());
                assert_eq!(trust_flags(&configured.argv(&launch).unwrap()), [explicit]);
            }
            for flag in ["--continue", "--no-session", "--session=/conflicting"] {
                let mut configured = h.clone();
                configured.command.push(flag.into());
                assert!(configured.argv(&launch).is_err(), "{flag}");
            }
            let external = Launch {
                private_cwd: false,
                ..launch
            };
            assert!(trust_flags(&h.argv(&external).unwrap()).is_empty());
        }
    }

    #[test]
    fn new_project_support_requires_session_compatibility_not_a_tool_profile() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        assert!(h.supports_lightweight());
        for flag in [
            "--",
            "--mode=rpc",
            "--session",
            "--no-session",
            "--print",
            "-r",
            "-c",
            "@file",
            "--mcp",
        ] {
            let mut conflicting = h.clone();
            conflicting.command.push(flag.into());
            assert!(!conflicting.supports_lightweight(), "{flag}");
        }
        for args in [
            vec!["-e", "/tmp/extra.ts"],
            vec!["--exclude-tools", "bash"],
            vec!["--tools=read,edit"],
            vec!["--no-tools"],
            vec!["--approve", "--skill", "/tmp/skill"],
        ] {
            let mut owner = h.clone();
            owner.command.extend(args.into_iter().map(str::to_owned));
            assert!(owner.supports_lightweight());
            assert_eq!(owner.validate_project_launch_options(), Ok(()));
        }
        for flag in ["--provider", "--api-key", "--model", "--thinking"] {
            let mut owner = h.clone();
            owner.command.push(format!("{flag}=explicit"));
            assert!(owner.supports_lightweight());
            assert!(owner.validate_project_launch_options().is_err(), "{flag}");
        }
    }

    #[test]
    fn project_mcp_validation_rejects_conflicts_but_not_model_controls() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        assert_eq!(h.validate_project_mcp(), Ok(()));

        for args in [
            vec!["--agent-dir", "/other-profile"],
            vec!["--agent-dir=/other-profile"],
            vec!["--mcp=server"],
            vec!["--mcp", "server"],
            vec!["--no-mcp"],
            vec!["--no-extensions"],
            vec!["-ne"],
            vec!["--continue"],
            vec!["--resume"],
            vec!["--no-session"],
            vec!["--session=/other/session.jsonl"],
            vec!["--fork"],
            vec!["--print", "prompt"],
            vec!["-r", "/other/session.jsonl"],
            vec!["-c"],
            vec!["@options.json"],
        ] {
            let mut conflicting = h.clone();
            conflicting
                .command
                .extend(args.iter().map(|arg| (*arg).to_owned()));
            assert!(conflicting.validate_project_mcp().is_err(), "{args:?}");
        }

        for args in [
            vec!["--model=anthropic/claude"],
            vec!["--thinking=high"],
            vec!["--provider=anthropic"],
            vec!["--api-key=inline"],
        ] {
            let mut model_control = h.clone();
            model_control
                .command
                .extend(args.iter().map(|arg| (*arg).to_owned()));
            assert_eq!(model_control.validate_project_mcp(), Ok(()), "{args:?}");
            assert!(model_control.validate_project_launch_options().is_err());
        }
    }

    #[test]
    fn regular_mcp_selection_keeps_explicit_owner_denials() {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path());
        let agent = AgentId::from("worker");
        let session = h.new_session(&agent);
        let inherit = Launch {
            agent: &agent,
            role: Role::Worker,
            session: &session,
            model: None,
            thinking: None,
            tools: None,
            exclude_tools: &[],
            mcp: Some(&McpSel::Inherit),
            private_cwd: false,
            headless: true,
        };
        for args in [vec!["--mcp", "server"], vec!["--mcp=server"]] {
            let mut configured = h.clone();
            configured
                .command
                .extend(args.into_iter().map(str::to_owned));
            assert!(configured.supports_lightweight());
            assert!(
                configured
                    .argv(&inherit)
                    .unwrap()
                    .starts_with(&configured.command)
            );
        }
        let mut no_builtin = h.clone();
        no_builtin.command.push("--no-mcp".into());
        assert!(
            no_builtin
                .argv(&inherit)
                .unwrap()
                .starts_with(&no_builtin.command)
        );
        let mut disabled = inherit;
        disabled.mcp = Some(&McpSel::None);
        assert_eq!(h.validate_project_mcp(), Ok(()));
        for headless in [true, false] {
            let disabled = Launch {
                headless,
                ..disabled
            };
            let argv = h.argv(&disabled).unwrap();
            assert!(argv.ends_with(&["--no-mcp".into()]));
            assert!(!argv.iter().any(|arg| arg == "--mcp"));
        }
        let argv = no_builtin.argv(&disabled).unwrap();
        assert_eq!(argv.iter().filter(|arg| *arg == "--no-mcp").count(), 1);
        for args in [vec!["--mcp", "server"], vec!["--mcp=server"]] {
            let mut explicit = h.clone();
            explicit.command.extend(args.into_iter().map(str::to_owned));
            assert!(explicit.argv(&disabled).unwrap().ends_with(&[
                "--no-mcp".into(),
                "--mcp".into(),
                String::new()
            ]));
        }
        // Explicit owner denials remain part of the command prefix, including
        // Pi's spelling for disabling discovery while loading the Demi bridge.
        let names = McpSel::Names(vec!["configured".into()]);
        let selected = Launch {
            mcp: Some(&names),
            ..disabled
        };
        for args in [
            vec!["--no-extensions"],
            vec!["-ne"],
            vec!["--mcp="],
            vec!["--mcp", ""],
            vec!["--mcp= , "],
        ] {
            let mut explicit = h.clone();
            explicit.command.extend(args.into_iter().map(str::to_owned));
            let argv = explicit.argv(&selected).unwrap();
            assert!(argv.starts_with(&explicit.command));
            assert!(
                !argv[explicit.command.len()..]
                    .iter()
                    .any(|arg| arg == "--mcp")
            );
        }
    }

    #[test]
    fn plain_tool_allowlists_get_bridge_names_but_modifiers_stay_unchanged() {
        assert_eq!(
            tools_with_bridge("read, edit, dispatch", Role::Worker),
            "read,edit,dispatch,send,send_ready,agents,stop,cleanup_plan,remove,wait,result,inbox,answer,board_read,board_post,artifact_publish"
        );
        for reserved in DIRECTOR_BRIDGE_TOOL_NAMES {
            assert!(
                tools_with_bridge("read", Role::Director)
                    .split(',')
                    .any(|tool| tool == reserved)
            );
        }
        assert_eq!(
            tools_with_bridge("+codemode,-write", Role::Director),
            "+codemode,-write"
        );
        assert_eq!(
            tools_with_bridge("read,+codemode", Role::Worker),
            "read,+codemode"
        );
    }

    #[test]
    fn hydration_since_comes_from_the_logged_request() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let input = d
            .encode(&HarnessCommand::Hydrate {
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
        assert!(matches!(&out[..], [Output::Hydrated(Ok(h))] if h.len() == 1));
        assert!(d.decode(reply.as_bytes(), Timestamp(2)).is_empty());
    }

    #[test]
    fn hydration_replays_logged_anchor_and_id_after_a_malformed_line() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        d.decode_input(
            br#"{"type":"get_entries","id":"d41","since":"leaf"}"#,
            Timestamp(1),
        );
        d.decode_input(br#"{"type":"get_entries","id":"d99""#, Timestamp(2));
        assert_eq!(
            d.encode(&HarnessCommand::GetState).unwrap().response_ids,
            ["d42"]
        );
        let reply = br#"{"type":"response","command":"get_entries","id":"d41","success":true,"data":{"entries":[{"type":"message","id":"new","parentId":"leaf","message":{"role":"user","content":"attached"}}],"leafId":"new"}}"#;
        assert!(matches!(
            &d.decode(reply, Timestamp(3))[..],
            [Output::Review(crate::driver::ReviewWitness::Boundary), Output::Hydrated(Ok(entries))] if entries.len() == 1
        ));
    }

    #[test]
    fn an_oversized_get_entries_answer_fails_the_hydration() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        // Pi's own field order.
        let head =
            br#"{"id":"d1","type":"response","command":"get_entries","success":true,"data":{"#;
        use crate::driver::ReviewWitness;

        let boundary = Output::Review(ReviewWitness::Boundary);
        let is_notice = |o: &Output, title: &str| matches!(o, Output::Event(AgentEvent::Update(SessionUpdate::Notice(n))) if n.title == title);
        // Unrequested: a boundary and the generic warning.
        let out = d.decode_oversized(head, 9_400_000, Timestamp(2));
        assert!(
            matches!(&out[..], [edge, o] if *edge == boundary && is_notice(o, "dropped an oversized Pi record")),
            "{out:?}"
        );
        let input = d
            .encode(&HarnessCommand::Hydrate { since: None })
            .unwrap()
            .lines
            .remove(0);
        d.decode_input(input.as_bytes(), Timestamp(1));
        // This intentionally matches a raw substring, not a command parsed
        // from JSON (the capped record need not be complete or valid JSON).
        for unrelated in [
            &br#"{"command": "get_entries","data":{"#[..],
            &br#"{"command":"get_entries_extra","data":{"#[..],
            &br#"{"type":"get_entries","data":{"#[..],
        ] {
            let out = d.decode_oversized(unrelated, 9_400_000, Timestamp(2));
            assert!(
                matches!(&out[..], [edge, o] if *edge == boundary && is_notice(o, "dropped an oversized Pi record")),
                "{out:?}"
            );
        }
        let out = d.decode_oversized(head, 9_400_000, Timestamp(2));
        let [notice, edge, Output::Hydrated(Err(e))] = &out[..] else {
            panic!("{out:?}");
        };
        assert_eq!(*edge, boundary);
        assert!(
            is_notice(notice, "couldn't load Pi's session after attach"),
            "{notice:?}"
        );
        assert_eq!(
            e,
            "couldn't load Pi's session after attach: response 9.4 MB exceeds the 8 MiB record cap"
        );
        // A huge agent_end is display-silent, but still closes review.
        let end = br#"{"type":"agent_end","messages":[{"role":"user""#;
        assert_eq!(d.decode_oversized(end, 9 << 20, Timestamp(3)), [boundary]);
    }

    #[test]
    fn interrupt_lines_keep_dialog_order_and_exclude_ui_response_ids() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        // Interrupt preserves Pi dialog key order and emits every line before
        // the clear-queue and abort RPCs. UI response ids are excluded.
        for native in ["q2", "q1"] {
            let request = serde_json::json!({
                "type": "extension_ui_request",
                "id": native,
                "method": "confirm",
                "title": "Continue?"
            })
            .to_string();
            d.decode(request.as_bytes(), Timestamp(2));
        }
        let interrupted = d.encode(&HarnessCommand::Interrupt).unwrap();
        assert_eq!(
            interrupted.lines,
            [
                r#"{"type":"extension_ui_response","id":"q1","cancelled":true}"#,
                r#"{"type":"extension_ui_response","id":"q2","cancelled":true}"#,
                r#"{"id":"d1","type":"clear_queue"}"#,
                r#"{"id":"d2","type":"abort"}"#,
            ]
        );
        assert_eq!(interrupted.response_ids, ["d1", "d2"]);
    }

    #[test]
    fn command_catalog_and_handled_prompt_are_normalized() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let encoded = d.encode(&HarnessCommand::GetCommands).unwrap();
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
            .encode(&HarnessCommand::Send {
                text: "/handled".into(),
                mode: SendMode::Auto,
                origin: demi_protocol::meta::Origin::Human,
            })
            .unwrap();
        assert_eq!(encoded.response_ids, ["d1".to_owned()]);
        let reply = r#"{"type":"response","id":"d1","command":"prompt","success":true,"data":{"disposition":"handled"}}"#;
        assert!(matches!(
            &d.decode(reply.as_bytes(), Timestamp(2))[..],
            [Output::Review(crate::driver::ReviewWitness::Boundary), Output::Control {
                result: Ok(ControlResponse::Prompt { handled: true, started: false }),
                ..
            }, Output::Accepted { id, result: Ok(()) }] if id == "d1"
        ));
    }

    #[test]
    fn idle_prompt_start_requires_explicit_disposition() {
        let h = harness(Path::new("/nonexistent"));
        for data in [
            json!({"disposition":"started"}),
            json!({"disposition":"handled"}),
            json!({"disposition":"queued"}),
            json!({"disposition":true}),
            json!({}),
            Value::Null,
        ] {
            let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
            let encoded = d
                .encode(&HarnessCommand::SendIdle {
                    text: "read the attachment".into(),
                    origin: Origin::Human,
                    attachment_prompt_excerpt: "read the attachment".into(),
                })
                .unwrap();
            let id = &encoded.response_ids[0];
            let reply =
                json!({"type":"response","id":id,"command":"prompt","success":true,"data":data});
            let result = d.decode(reply.to_string().as_bytes(), Timestamp(2));
            assert!(
                matches!(result.iter().find(|o| matches!(o, Output::Control { .. })), Some(Output::Control { request_id, result: Ok(ControlResponse::Prompt { started, .. }) }) if request_id == id && *started == (data["disposition"] == "started")),
                "{result:?}"
            );
        }
    }

    #[test]
    fn prompt_refusal_preserves_response_id_and_both_error_paths() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        for (error, control_error, receipt_error) in [
            (Some("no model"), "no model", "no model"),
            (None, "Pi refused prompt", "prompt refused"),
        ] {
            let mut reply =
                json!({"type":"response","command":"prompt","id":"d41","success":false});
            if let Some(error) = error {
                reply["error"] = json!(error);
            }
            let notice = Notice::new(NoticeSeverity::Warning, "pi rejected prompt")
                .description(error.map(str::to_owned));
            assert_eq!(
                d.decode(&serde_json::to_vec(&reply).unwrap(), Timestamp(2)),
                [
                    Output::Review(crate::driver::ReviewWitness::Boundary),
                    Output::Event(AgentEvent::Update(SessionUpdate::Notice(notice))),
                    Output::Control {
                        request_id: "d41".into(),
                        result: Err(control_error.into()),
                    },
                    Output::Accepted {
                        id: "d41".into(),
                        result: Err(receipt_error.into()),
                    },
                ]
            );
        }
    }

    #[test]
    fn state_never_confirms_an_ambiguous_provider_model_pair() {
        let h = harness(Path::new("/nonexistent"));
        for (provider, id, expected) in [
            ("router", "vendor/model", Some("router/vendor/model")),
            ("router/vendor", "model", None),
            ("", "router/model", None),
            ("router", "", None),
        ] {
            let mut driver = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
            let probe = driver
                .encode(&HarnessCommand::GetState)
                .unwrap()
                .lines
                .remove(0);
            driver.decode_input(probe.as_bytes(), Timestamp(1));
            let reply = json!({"type":"response", "id":"d1", "command":"get_state", "success":true,
                "data":{"isStreaming": false, "model":{"provider":provider,"id":id}, "thinkingLevel":"low"}});
            assert!(matches!(
                driver.decode(reply.to_string().as_bytes(), Timestamp(2)).as_slice(),
                [Output::Review(crate::driver::ReviewWitness::Boundary), Output::Probed, Output::Control {result: Ok(ControlResponse::SessionState {model, thinking, ..}), ..}]
                if model.as_deref() == expected && thinking.as_deref() == Some("low")
            ));
        }
    }

    #[test]
    fn responses_become_probe_and_hydration_outputs() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        assert_eq!(d.idle(), Idle::Unconfirmed);
        let send = HarnessCommand::Send {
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
        let probe = d.encode(&HarnessCommand::GetState).unwrap().lines.remove(0);
        d.decode_input(probe.as_bytes(), Timestamp(1));
        let reply = r#"{"type":"response","id":"d1","command":"get_state","success":true,"data":{"isStreaming":false}}"#;
        let out = d.decode(reply.as_bytes(), Timestamp(2));
        assert!(matches!(
            out.as_slice(),
            [
                Output::Review(crate::driver::ReviewWitness::Boundary),
                Output::Probed,
                Output::Control {
                    result: Ok(ControlResponse::SessionState { .. }),
                    ..
                }
            ]
        ));
        assert_eq!(d.idle(), Idle::Confirmed);

        let mut queued = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let probe = queued
            .encode(&HarnessCommand::GetState)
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

        d.decode_input(br#"{"type":"clear_queue","id":"d9"}"#, Timestamp(2));
        let cleared = r#"{"type":"response","id":"d9","command":"clear_queue","success":true,"data":{"steering":["s1"],"followUp":["f1","f2"]}}"#;
        assert_eq!(
            d.decode(cleared.as_bytes(), Timestamp(2)),
            [
                Output::Review(crate::driver::ReviewWitness::Boundary),
                Output::QueueCleared {
                    request_id: "d9".into(),
                    owner: vec!["s1".into(), "f1".into(), "f2".into()],
                    others: Vec::new(),
                    warning: None,
                }
            ]
        );

        // What an agent or the director queued never goes to the owner; the
        // same text in the other queue stays the owner's.
        use demi_protocol::daemon::SendMode;
        let (mut steering, mut follow_up) = (Vec::new(), Vec::new());
        for (text, origin, mode) in [
            ("from w", Origin::Agent, SendMode::FollowUp),
            ("same", Origin::Agent, SendMode::FollowUp),
            ("same", Origin::Human, SendMode::Steer),
            ("mine", Origin::Human, SendMode::FollowUp),
        ] {
            let send = d
                .encode(&HarnessCommand::Send {
                    text: text.into(),
                    mode,
                    origin,
                })
                .unwrap();
            d.decode_input(send.lines[0].as_bytes(), Timestamp(2));
            let id = serde_json::from_str::<Value>(&send.lines[0]).unwrap()["id"].clone();
            if mode == SendMode::FollowUp {
                follow_up.push(text);
            } else {
                steering.push(text);
            }
            let snapshot =
                serde_json::json!({"type":"queue_update","steering":steering,"followUp":follow_up});
            d.decode(snapshot.to_string().as_bytes(), Timestamp(2));
            let queued = serde_json::json!({"type":"response","id":id,"command":"prompt","success":true,"data":{"disposition":"queued"}});
            d.decode(queued.to_string().as_bytes(), Timestamp(2));
        }
        d.decode_input(br#"{"type":"clear_queue","id":"d99"}"#, Timestamp(2));
        d.decode(
            br#"{"type":"queue_update","steering":[],"followUp":[]}"#,
            Timestamp(2),
        );
        let cleared = r#"{"type":"response","id":"d99","command":"clear_queue","success":true,"data":{"steering":["same"],"followUp":["from w","same","mine"]}}"#;
        assert_eq!(
            d.decode(cleared.as_bytes(), Timestamp(2)).last(),
            Some(&Output::QueueCleared {
                request_id: "d99".into(),
                owner: vec!["same".into(), "mine".into()],
                warning: None,
                others: vec![
                    QueuedMessage {
                        text: "from w".into(),
                        follow_up: true,
                        origin: Some(Origin::Agent),
                    },
                    QueuedMessage {
                        text: "same".into(),
                        follow_up: true,
                        origin: Some(Origin::Agent),
                    },
                ],
            })
        );

        let request = d.encode(&HarnessCommand::Hydrate { since: None }).unwrap();
        d.decode_input(request.lines[0].as_bytes(), Timestamp(2));
        let refused = r#"{"type":"response","id":"d2","command":"get_entries","success":false,"error":"Entry not found: x"}"#;
        assert_eq!(
            d.decode(refused.as_bytes(), Timestamp(3)).last(),
            Some(&Output::Hydrated(Err("Entry not found: x".into())))
        );
    }
}
