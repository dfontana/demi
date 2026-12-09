//! Launching and driving `pi --mode rpc` (REFERENCE › Pi RPC).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use demi_protocol::acp::{Notice, NoticeSeverity, SessionUpdate};
use demi_protocol::agent::{ContextUsage, HarnessId, McpSel, Role, SessionRef, UsageSnapshot};
use demi_protocol::control::{AgentCommand, CompactResult, ModelInfo, SessionStats};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::{AgentId, Timestamp};
use demi_protocol::meta::Origin;

use super::{Decoded, PiCodec, RECORD_CAP_LABEL, commands, entry_tail, hydrate_entries, wire};
use crate::command::HarnessCommand;
use crate::driver::{ControlResponse, Driver, EncodedCommand, Harness, Idle, Launch, Output};
use crate::tools::{DEMI_BRIDGE_TOOL_NAMES, DIRECTOR_CREATE_TOOL};

/// Validate Pi's exact, case-sensitive launch thinking levels. Pure policy:
/// config validation needs neither a configured command nor a live process.
pub fn validate_thinking(level: &str) -> Result<(), String> {
    if matches!(
        level,
        "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
    ) {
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
    for name in names
        .into_iter()
        .chain(DEMI_BRIDGE_TOOL_NAMES)
        .chain((role == Role::Director).then_some(DIRECTOR_CREATE_TOOL))
    {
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
}

impl Harness for PiHarness {
    fn direct_pi(&self) -> bool {
        self.command == ["pi"]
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
            argv.extend(["--tools".into(), tools_with_bridge(tools, l.role)]);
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

pub(crate) struct PiDriver {
    codec: PiCodec,
    agent: AgentId,
    cwd: PathBuf,
    /// The `since` of the logged `get_entries` awaiting its answer.
    hydrating: Option<Option<String>>,
}

impl Driver for PiDriver {
    fn encode(&mut self, cmd: &HarnessCommand) -> Result<EncodedCommand, String> {
        self.codec
            .encode_with_responses(cmd)
            .map_err(|e| e.to_string())
    }

    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Output> {
        let mut out = Vec::new();
        for d in self.codec.decode(line, at) {
            match d {
                Decoded::Event(e) => out.push(Output::Event(e)),
                Decoded::Settled(s) => out.push(Output::Settled(s)),
                Decoded::TurnEnded => out.push(Output::TurnEnded),
                // A queued prompt is accepted only once Pi consumes it.
                Decoded::Consumed(id) => out.push(Output::Accepted { id, result: Ok(()) }),
                Decoded::Cleared(id) => out.push(Output::Accepted {
                    id,
                    result: Err("removed from Pi's queue before it ran".into()),
                }),
                Decoded::QueueCleared(cleared) => {
                    // Demi's own pushes go back to their pending deliveries,
                    // not to the owner.
                    let (mut owner, mut others) = (Vec::new(), Vec::new());
                    for m in cleared {
                        match m.origin {
                            Some(Origin::Demi) => {}
                            Some(Origin::Human) | None => owner.push(m.text),
                            Some(Origin::Agent | Origin::Director | Origin::Harness) => {
                                others.push(m)
                            }
                        }
                    }
                    out.push(Output::QueueCleared { owner, others });
                }
                Decoded::Response(r) if r.command == wire::PROMPT => {
                    out.extend(control_response(&r));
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
                Decoded::Response(r) if r.command == wire::GET_STATE => {
                    out.push(Output::Probed);
                    out.extend(control_response(&r));
                }
                Decoded::Response(r) if r.command == wire::GET_ENTRIES => {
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
                // Its texts arrived as `QueueCleared`.
                Decoded::Response(r) if r.command == wire::CLEAR_QUEUE => {}
                Decoded::Response(r) => {
                    out.extend(control_response(&r));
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
                "response {:.1} MB exceeds the {RECORD_CAP_LABEL} record cap",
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
            && r["type"] == wire::GET_ENTRIES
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

    fn history_gap(&mut self) {
        self.codec.history_gap();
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

    fn is_compacting(&self) -> bool {
        self.codec.is_compacting()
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

fn control_response(response: &super::PiResponse) -> Option<Output> {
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
                    .map(|model| format!("{}/{}", model.provider, model.id)),
                thinking: response.data["thinkingLevel"].as_str().map(str::to_owned),
                session_name: response.data["sessionName"].as_str().map(str::to_owned),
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

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::SendMode;
    use demi_protocol::control::{CommandAction, CommandSource};
    use demi_protocol::event::QueuedMessage;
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
    fn plain_tool_allowlists_get_bridge_names_but_modifiers_stay_unchanged() {
        assert_eq!(
            tools_with_bridge("read, edit, dispatch", Role::Worker),
            "read,edit,dispatch,send,agents,stop,remove,wait,result,inbox,answer,board_read,board_post,artifact_publish"
        );
        assert!(
            tools_with_bridge("read", Role::Director)
                .split(',')
                .any(|tool| tool == DIRECTOR_CREATE_TOOL)
        );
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
                matches!(&out[..], [o] if is_notice(o, "dropped an oversized Pi record")),
                "{out:?}"
            );
        }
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
    fn interrupt_lines_keep_dialog_order_and_exclude_ui_response_ids() {
        let mut codec = PiCodec::new(AgentId::from("a"), 1, "session", "/repo");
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
            codec.decode(request.as_bytes(), Timestamp(2));
        }
        let interrupted = codec
            .encode_with_responses(&HarnessCommand::Interrupt)
            .unwrap();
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
            [Output::Control {
                result: Ok(ControlResponse::Prompt { handled: true }),
                ..
            }, Output::Accepted { id, result: Ok(()) }] if id == "d1"
        ));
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
                .encode(&HarnessCommand::Send {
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
