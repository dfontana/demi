//! The harness-neutral seam demid drives. A [`Harness`] knows
//! how to launch one harness; a [`Driver`] is the codec state of one launch. demid writes what `encode`
//! returns to the shim and feeds every log record back through `decode`.

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use demi_protocol::agent::{HarnessId, McpSel, ReportOutcome, Role, SessionRef, UsageSnapshot};
use demi_protocol::authority::ProjectAuthority;
use demi_protocol::control::{AgentCommand, CompactResult, ModelInfo, SessionStats};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::{AgentEvent, QueuedMessage, TranscriptEntry};
use demi_protocol::ids::{AgentId, Timestamp};

use crate::command::HarnessCommand;

/// A set of stdin lines and their Pi-style response ids, returned to the
/// daemon without exposing the harness wire format.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EncodedCommand {
    pub lines: Vec<String>,
    /// IDs of correlated responses in command order (excluding unacknowledged
    /// lines). Interrupt and Dequeue must put the queue clear's ID first,
    /// not a dialog cancellation ID or the abort ID.
    pub response_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlResponse {
    /// A prompt's acceptance. `handled`: it did not start or queue a run
    /// (an extension command handled it), so no run events will follow.
    Prompt {
        handled: bool,
        /// Affirmative native evidence, not inferred from absence of a queue.
        started: bool,
    },
    /// Only explicit dispositions for a known topic prompt. A startup
    /// failure/malformed response must not masquerade as native refusal.
    TopicPrompt(TopicPromptReceipt),
    Commands(Vec<AgentCommand>),
    Models(Vec<ModelInfo>),
    ThinkingLevels(Vec<String>),
    Compact(CompactResult),
    ModelChanged(ModelInfo),
    ThinkingChanged,
    SessionState {
        model: Option<String>,
        thinking: Option<String>,
        session_name: Option<String>,
        session_file: Option<PathBuf>,
        /// The reply affirmatively reports no streaming, compaction or queued input.
        quiescent: bool,
    },
    SessionStats(SessionStats),
    SessionNamed,
    Exported(String),
    AssistantText(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopicPromptReceipt {
    Started,
    Queued,
    Refused(String),
}

pub trait Harness: Debug + Send + Sync {
    fn id(&self) -> HarnessId;
    /// Whether this configuration launches the standard Pi writer directly.
    fn direct_pi(&self) -> bool {
        false
    }
    /// This adapter can start a new workspace-free project session.
    fn supports_lightweight(&self) -> bool {
        false
    }
    /// The launcher can honor owner model/thinking overrides without
    /// conflicting launcher options. No process or credential inspection.
    fn validate_project_launch_options(&self) -> Result<(), String> {
        Err("this harness has no project launch options".into())
    }
    /// Validate that a project MCP selection can be applied without being
    /// overridden or disabled by configured launcher/session options.
    fn validate_project_mcp(&self) -> Result<(), String> {
        Err("this harness has no project MCP selection".into())
    }
    /// The session a new agent starts on.
    fn new_session(&self, agent: &AgentId) -> SessionRef;
    /// Can Demi select a specific persistent session for a conversation change?
    fn validate_conversation_launch(&self) -> Result<(), String> {
        Ok(())
    }
    /// The harness argv for one launch. Prepares what the launch needs on
    /// disk, so it also checks an attach can start.
    fn argv(&self, launch: &Launch) -> Result<Vec<String>, String>;
    /// Codec state for one launch; `launch` keeps ids unique across relaunches.
    fn driver(&self, agent: AgentId, launch: u32, cwd: PathBuf) -> Box<dyn Driver>;
    /// The id of the session's last saved entry: where hydration resumes.
    fn entry_tail(&self, session: &SessionRef) -> Option<String>;
    /// Pi's own TUI commands which can be listed even when the process is
    /// parked. Dynamic commands are discovered only from a live session.
    fn builtin_commands(&self) -> Vec<AgentCommand> {
        Vec::new()
    }
    /// Reject input that is not a prompt in this harness (for example Pi's
    /// interactive shell-command syntax).
    fn validate_prompt(&self, _text: &str) -> Result<(), String> {
        Ok(())
    }
    /// Known launch thinking syntax, not a specific live model's capabilities.
    fn launch_thinking_levels(&self) -> &'static [&'static str] {
        &[]
    }
    /// Validate a launch thinking selection without launching the harness.
    /// No restriction unless a harness defines one.
    fn validate_thinking(&self, _level: &str) -> Result<(), String> {
        Ok(())
    }
    /// Validate a launch tool selection, without changing the forwarded value.
    /// No restriction unless a harness defines one.
    fn validate_tools(&self, _tools: &str) -> Result<(), String> {
        Ok(())
    }
}

pub struct Launch<'a> {
    pub agent: &'a AgentId,
    pub role: Role,
    pub session: &'a SessionRef,
    pub model: Option<&'a str>,
    pub thinking: Option<&'a str>,
    /// Optional Pi `--tools` selection resolved at dispatch.
    pub tools: Option<&'a str>,
    /// Pi `--exclude-tools` names (the director's `[director] exclude_tools`).
    pub exclude_tools: &'a [String],
    /// MCP selection resolved at dispatch (M2-09).
    pub mcp: Option<&'a McpSel>,
    /// The verified cwd is inside Demi's private agent state, not a checkout.
    pub private_cwd: bool,
    /// Driven over stdio (true) or the interactive TUI.
    pub headless: bool,
}

/// Whether the harness is known to be idle, for releasing an attach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idle {
    Confirmed,
    /// Ask with `HarnessCommand::GetState`; its answer comes back as `Probed`.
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
    /// A manifest-proven binding, emitted immediately before its settlement.
    TopicReply(TopicReplyWitness),
    /// Live sideband only: never project this into the transcript or UI.
    Review(ReviewWitness),
    /// The answer to `HarnessCommand::Hydrate`. Never submit these entries to the harness.
    Hydrated(Result<Vec<TranscriptEntry>, String>),
    /// What a queue clear (interrupt or dequeue) took out of the harness's
    /// queue, in order: the owner's texts, and messages other agents sent
    /// (Demi's own pushes are left to their pending deliveries).
    QueueCleared {
        request_id: String,
        owner: Vec<String>,
        /// Each with its sender's origin, never the owner's or Demi's.
        others: Vec<QueuedMessage>,
        /// The clear succeeded but some removed text could not be attributed.
        warning: Option<String>,
    },
    /// A correlated queue clear was rejected or not confirmed by the harness.
    QueueClearFailed {
        request_id: String,
        error: String,
    },
    /// A correlated, normalized reply to a control operation or `prompt`.
    Control {
        request_id: String,
        result: Result<ControlResponse, String>,
    },
}

/// Harness evidence, not authority. The daemon still checks the exact
/// admitted prompt, active launch, execution and artifact edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewWitness {
    /// Withdraw any preceding input witness. Only a complete, correlated
    /// user message carries a prompt ID; acceptance alone is not input.
    Input(Option<String>),
    Executing(String),
    Finished(String),
    Boundary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicReplyWitness {
    pub link: demi_protocol::topics::TopicLinkV2,
    pub opening_id: String,
    pub message_id: String,
}

/// Harness evidence only; the daemon must still verify live project authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportWitness {
    pub authority: ProjectAuthority,
    pub outcome: ReportOutcome,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settlement {
    /// Normalized assistant entry for this final message, when the live stream identified it.
    pub source_message_id: Option<String>,
    pub text: String,
    pub status: TurnStatus,
    /// The error message of an `Error`/`RateLimited` turn.
    pub error: Option<String>,
    pub usage: Option<UsageSnapshot>,
    pub report: Option<ReportWitness>,
}

pub trait Driver: Send {
    /// Stdin lines (no LF). Changes no state but id allocation: lines take
    /// effect when they come back from the log through `decode_input`.
    fn encode(&mut self, cmd: &HarnessCommand) -> Result<EncodedCommand, String>;
    /// One stdout record.
    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Output>;
    /// A stdout record over the shim's 8 MiB cap: only its first `head`
    /// bytes and its full length are known.
    fn decode_oversized(&mut self, head: &[u8], bytes: u64, at: Timestamp) -> Vec<Output>;
    /// One logged stdin line.
    fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent>;
    /// Drain a review invalidation at a non-stdout edge (such as logged
    /// stdin abort). Live callers must check immediately after that edge,
    /// rather than wait for the next stdout record or transport shutdown.
    fn take_review_boundary(&mut self) -> bool {
        false
    }
    /// Requests whose deadline passed by `now`.
    fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent>;
    fn next_deadline(&self) -> Option<Timestamp>;
    /// Query-time replay detected a discontinuity in this launch journal.
    /// Preserve displayable history, but fence identities and provenance
    /// that depend on a complete sequence of records.
    fn history_gap(&mut self) {}
    /// The harness is gone: close what it left open.
    fn finish(&mut self) -> Vec<AgentEvent>;
    /// Optional normalized policy inputs for adapters. Harness wire formats
    /// and their interpretation remain inside `demi-adapters`.
    fn set_rate_limit_patterns(&mut self, _patterns: &[String]) {}
    /// Running, or input sent that the harness has not started on yet.
    fn is_busy(&self) -> bool;
    /// Compaction may run outside an outer agent turn.
    fn is_compacting(&self) -> bool {
        false
    }
    /// Monotonic per-launch outer agent-run identity. Manual compaction and
    /// automatic retries inside an unsettled run do not advance it.
    fn run_generation(&self) -> u64 {
        0
    }
    /// Digest emitted by the current launch's private project-MCP startup
    /// probe, when the harness supplied a valid marker.
    fn project_mcp_digest(&self) -> Option<&str> {
        None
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
