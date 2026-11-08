//! The harness-neutral seam demid drives (DESIGN §6). A [`Harness`] knows
//! how to launch one harness; a [`Driver`] is the codec state of one launch. demid writes what `encode`
//! returns to the shim and feeds every log record back through `decode`.

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use demi_protocol::agent::{HarnessId, McpSel, SessionRef, UsageSnapshot};
use demi_protocol::control::{AgentCommand as CommandInfo, CompactResult, ModelInfo, SessionStats};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::{AgentEvent, TranscriptEntry};
use demi_protocol::ids::{AgentId, Timestamp};
use demi_protocol::meta::Origin;

use crate::command::AgentCommand;

/// Display-only history read from the harness after an attach, appended to
/// the display.
#[derive(Debug, Clone, PartialEq)]
pub struct Hydration {
    pub entries: Vec<TranscriptEntry>,
}

/// A set of stdin lines and their Pi-style response ids, returned to the
/// daemon without exposing the harness wire format.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EncodedCommand {
    pub lines: Vec<String>,
    pub response_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptDisposition {
    Started,
    Queued,
    Handled,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlResponse {
    Prompt(PromptDisposition),
    Commands(Vec<CommandInfo>),
    Models(Vec<ModelInfo>),
    ThinkingLevels(Vec<String>),
    Compact(CompactResult),
    ModelChanged(ModelInfo),
    ThinkingChanged,
    SessionState {
        model: Option<String>,
        thinking: Option<String>,
        session_name: Option<String>,
    },
    SessionStats(SessionStats),
    SessionNamed,
    Exported(String),
    AssistantText(Option<String>),
}

pub trait Harness: Debug + Send + Sync {
    fn id(&self) -> HarnessId;
    /// The session a new agent starts on.
    fn new_session(&self, agent: &AgentId) -> SessionRef;
    /// The harness argv for one launch. Prepares what the launch needs on
    /// disk, so it also checks an attach can start.
    fn argv(&self, launch: &Launch) -> Result<Vec<String>, String>;
    /// Codec state for one launch; `launch` keeps ids unique across relaunches.
    fn driver(&self, agent: AgentId, launch: u32, cwd: PathBuf) -> Box<dyn Driver>;
    /// The id of the session's last saved entry: where hydration resumes.
    fn entry_tail(&self, session: &SessionRef) -> Option<String>;
    /// Pi's own TUI commands which can be listed even when the process is
    /// parked. Dynamic commands are discovered only from a live session.
    fn builtin_commands(&self) -> Vec<CommandInfo> {
        Vec::new()
    }
    /// Reject input that is not a prompt in this harness (for example Pi's
    /// interactive shell-command syntax).
    fn validate_prompt(&self, _text: &str) -> Result<(), String> {
        Ok(())
    }
    /// Validate a launch thinking selection without launching the harness.
    /// The default retains Pi validation for existing Pi implementers;
    /// other harnesses define their own policy by overriding this hook.
    fn validate_thinking(&self, level: &str) -> Result<(), String> {
        match self.id() {
            HarnessId::Pi => crate::pi::validate_thinking(level),
            _ => Ok(()),
        }
    }
    /// Validate a launch tool selection, without changing the forwarded value.
    /// As with thinking, existing Pi implementers retain Pi's policy while
    /// other harnesses have no default restrictions.
    fn validate_tools(&self, tools: &str) -> Result<(), String> {
        match self.id() {
            HarnessId::Pi => crate::pi::validate_tools(tools),
            _ => Ok(()),
        }
    }
}

pub struct Launch<'a> {
    pub agent: &'a AgentId,
    pub session: &'a SessionRef,
    pub model: Option<&'a str>,
    pub thinking: Option<&'a str>,
    /// Optional Pi `--tools` selection resolved at dispatch.
    pub tools: Option<&'a str>,
    /// Pi `--exclude-tools` names (the director's `[director] exclude_tools`).
    pub exclude_tools: &'a [String],
    /// MCP selection resolved at dispatch (M2-09).
    pub mcp: Option<&'a McpSel>,
    /// Driven over stdio (true) or the interactive TUI.
    pub headless: bool,
}

/// Whether the harness is known to be idle, for releasing an attach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idle {
    Confirmed,
    /// Ask with `AgentCommand::GetState`; its answer comes back as `Probed`.
    Unconfirmed,
    /// Sent input is not acknowledged yet; a probe now would prove nothing.
    AwaitingReceipts,
}

// Events are large ACP values but short-lived; boxing them buys nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Event(AgentEvent),
    /// One fully settled run, never an intermediate low-level agent_end.
    Settled(Settlement),
    /// A correlated prompt receipt from the harness, not the shim write.
    Accepted {
        id: String,
        result: Result<(), String>,
    },
    /// The answer to an idle probe arrived.
    Probed,
    /// One model turn ended mid-run: a cheap point to refresh usage/context.
    TurnEnded,
    /// The answer to `AgentCommand::Hydrate`. Never submit these entries to the harness.
    Hydrated(Result<Hydration, String>),
    /// What a queue clear (interrupt or dequeue) took out of the harness's
    /// queue, in order: the owner's texts, and messages other agents sent
    /// (Demi's own pushes are left to their pending deliveries).
    QueueCleared {
        owner: Vec<String>,
        others: Vec<ClearedMessage>,
    },
    /// A correlated, normalized reply to a control operation or `prompt`.
    Control {
        request_id: String,
        result: Result<ControlResponse, String>,
    },
}

/// A queued message another agent (or the director) sent, taken out by a
/// queue clear; it is not the owner's to edit.
#[derive(Debug, Clone, PartialEq)]
pub struct ClearedMessage {
    pub text: String,
    pub follow_up: bool,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settlement {
    pub text: String,
    pub status: TurnStatus,
    /// The error message of an `Error`/`RateLimited` turn.
    pub error: Option<String>,
    pub usage: Option<UsageSnapshot>,
}

pub trait Driver: Send {
    /// Correlation ids in encoded sends. Opaque to the daemon.
    fn send_id(&self, _line: &str) -> Option<String> {
        None
    }
    /// Stdin lines (no LF). Changes no state but id allocation: lines take
    /// effect when they come back from the log through `decode_input`.
    fn encode(&mut self, cmd: &AgentCommand) -> Result<EncodedCommand, String>;
    /// One stdout record.
    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Output>;
    /// A stdout record over the shim's 8 MiB cap: only its first `head`
    /// bytes and its full length are known.
    fn decode_oversized(&mut self, head: &[u8], bytes: u64, at: Timestamp) -> Vec<Output>;
    /// One logged stdin line.
    fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent>;
    /// Requests whose deadline passed by `now`.
    fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent>;
    fn next_deadline(&self) -> Option<Timestamp>;
    /// The harness is gone: close what it left open.
    fn finish(&mut self) -> Vec<AgentEvent>;
    /// Optional normalized policy inputs for adapters. Harness wire formats
    /// and their interpretation remain inside `demi-adapters`.
    fn set_rate_limit_patterns(&mut self, _patterns: &[String]) {}
    /// Running, or input sent that the harness has not started on yet.
    fn is_busy(&self) -> bool;
    /// Monotonic per-launch outer agent-run identity. Manual compaction and
    /// automatic retries inside an unsettled run do not advance it.
    fn run_generation(&self) -> u64 {
        0
    }
    fn has_open_requests(&self) -> bool;
    fn idle(&self) -> Idle;
}

/// The harness `id`, configured from the environment.
pub fn from_env(id: &HarnessId, data: &Path) -> Result<Arc<dyn Harness>, String> {
    match id {
        HarnessId::Pi => Ok(Arc::new(crate::pi::PiHarness::from_env(data)?)),
        other => Err(format!("harness {other:?} is not supported yet")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An existing implementer with only the required, pre-hook methods.
    #[derive(Debug)]
    struct ExistingHarness(HarnessId);

    impl Harness for ExistingHarness {
        fn id(&self) -> HarnessId {
            self.0.clone()
        }
        fn new_session(&self, _: &AgentId) -> SessionRef {
            panic!("validation must not create a session")
        }
        fn argv(&self, _: &Launch) -> Result<Vec<String>, String> {
            panic!("validation must not prepare a launch")
        }
        fn driver(&self, _: AgentId, _: u32, _: PathBuf) -> Box<dyn Driver> {
            panic!("validation must not create a driver")
        }
        fn entry_tail(&self, _: &SessionRef) -> Option<String> {
            panic!("validation must not read a session")
        }
    }

    #[test]
    fn validation_defaults_preserve_existing_pi_implementers_without_restricting_other_harnesses() {
        let pi: &dyn Harness = &ExistingHarness(HarnessId::Pi);
        assert_eq!(pi.validate_thinking("high"), Ok(()));
        assert_eq!(
            pi.validate_thinking("High"),
            Err("unsupported Pi thinking level `High`".into())
        );
        assert_eq!(pi.validate_tools("+unknown,-write"), Ok(()));
        assert_eq!(
            pi.validate_tools("read,+edit"),
            Err("Pi --tools cannot mix a plain allowlist with +name/-name modifiers".into())
        );
        for id in [HarnessId::Claude, HarnessId::Acp("test".into())] {
            let h: &dyn Harness = &ExistingHarness(id);
            assert_eq!(h.validate_thinking("not-a-Pi-level"), Ok(()));
            assert_eq!(h.validate_tools("read,+edit"), Ok(()));
        }
    }
}
