//! The harness-neutral seam demid drives (DESIGN §6). A [`Harness`] knows
//! how to launch one harness and settle its session after an attach; a
//! [`Driver`] is the codec state of one launch. demid writes what `encode`
//! returns to the shim and feeds every log record back through `decode`.

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use demi_protocol::agent::{HarnessId, SessionRef};
use demi_protocol::event::{AgentEvent, TranscriptEntry};
use demi_protocol::ids::{AgentId, Timestamp};

use crate::command::AgentCommand;

/// Display-only history read from the harness after an attach. It is always
/// appended: a session switch keeps the earlier display behind a marker.
#[derive(Debug, Clone, PartialEq)]
pub struct Hydration {
    pub entries: Vec<TranscriptEntry>,
}

pub trait Harness: Debug + Send + Sync {
    fn id(&self) -> HarnessId;
    /// The session a new agent starts on.
    fn new_session(&self, agent: &AgentId) -> SessionRef;
    /// The agent's own session directory (bounds drift settlement).
    fn session_dir(&self, agent: &AgentId) -> PathBuf;
    /// The harness argv for one launch. Prepares what the launch needs on
    /// disk, so it also checks an attach can start.
    fn argv(&self, launch: &Launch) -> Result<Vec<String>, String>;
    /// Codec state for one launch; `launch` keeps ids unique across relaunches.
    fn driver(&self, agent: AgentId, launch: u32, cwd: PathBuf) -> Box<dyn Driver>;
    /// The session to continue on after an interactive run, with a notice
    /// when it changed or is uncertain (DESIGN §8).
    fn settle(&self, drift: &Drift) -> (SessionRef, Option<String>);
    /// The id of the session's last saved entry: where hydration resumes.
    fn entry_tail(&self, session: &SessionRef) -> Option<String>;
}

pub struct Launch<'a> {
    pub agent: &'a AgentId,
    pub session: &'a SessionRef,
    pub model: Option<&'a str>,
    pub thinking: Option<&'a str>,
    /// Driven over stdio (true) or the interactive TUI.
    pub headless: bool,
}

/// What an attach left behind.
pub struct Drift<'a> {
    /// The session-trace file the bridge wrote while attached.
    pub trace: &'a Path,
    pub original: &'a SessionRef,
    pub session_dir: &'a Path,
    /// When the attach began; older session files are not candidates.
    pub since: Timestamp,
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
    /// The answer to an idle probe arrived.
    Probed,
    /// The answer to `AgentCommand::Hydrate`. Never submit these entries to the harness.
    Hydrated(Result<Hydration, String>),
    /// The texts an interrupt took out of the harness's queue, in order.
    QueueCleared(Vec<String>),
}

pub trait Driver: Send {
    /// Stdin lines (no LF). Changes no state but id allocation: lines take
    /// effect when they come back from the log through `decode_input`.
    fn encode(&mut self, cmd: &AgentCommand) -> Result<Vec<String>, String>;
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
    /// Running, or input sent that the harness has not started on yet.
    fn is_busy(&self) -> bool;
    fn has_open_requests(&self) -> bool;
    fn idle(&self) -> Idle;
}

/// The harness `id`, configured from the environment.
pub fn from_env(id: &HarnessId, state: &Path, data: &Path) -> Result<Arc<dyn Harness>, String> {
    match id {
        HarnessId::Pi => Ok(Arc::new(crate::pi::PiHarness::from_env(state, data)?)),
        other => Err(format!("harness {other:?} is not supported yet")),
    }
}
