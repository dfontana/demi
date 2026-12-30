//! Pure Pi RPC codec: stdout records in, `AgentEvent`s out; commands in,
//! stdin lines out. It keeps just enough state to reassemble streams.
//!
//! State changes come only from decoding the shim log, both directions:
//! `decode` for stdout and `decode_input` for the stdin lines the shim wrote.
//! `encode` validates and allocates ids but changes nothing else, so
//! replaying a launch's log through a fresh codec rebuilds exactly the state
//! and events the live run had.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use demi_protocol::acp::{
    BooleanPropertySchema, CompactionStatus, CompactionUpdate, Content, ContentBlock, ContentChunk,
    CreateElicitationRequest, Diff, ElicitationAction, ElicitationFormMode, ElicitationSchema,
    ElicitationSessionScope, ImageContent, MessageId, Notice, NoticeSeverity, SessionInfoUpdate,
    SessionUpdate, StringPropertySchema, TextContent, ToolCall, ToolCallContent, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields,
};
use demi_protocol::agent::{RunStatus, UsageSnapshot};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::{AgentEvent, QueuedMessage, WidgetPlacement};
use demi_protocol::ids::{AgentId, RequestId, Timestamp};
use demi_protocol::interaction::{
    CloseOutcome, InteractionRequest, InteractionResponse, RequestBody,
};
use demi_protocol::meta::{CodemodeCall, CodemodeRole, DemiMeta, Origin, ProjectReplyContext};
use serde_json::{Value, json};

use super::harness::PiSessionStats;
use super::{RECORD_CAP_LABEL, wire};
use crate::command::{HarnessCommand, SendMode};
use crate::driver::ReviewWitness;
use crate::tools::{Class, classify_pi, describe_pi, pi_dispatch_result_title};
use serde::Deserialize;

mod driver;
mod pending;
mod project_reply;
mod project_report;
mod project_result;
mod project_wait;
mod review;
use pending::PendingPrompts;
use project_reply::ProjectReply;
use project_report::ProjectReport;
use project_result::{ProjectOpening, ProjectPrompt, ProjectWitness};
use project_wait::WaitSources;

/// The form property that carries a dialog's answer.
pub(crate) const ANSWER: &str = "answer";
const PROJECT_MCP_STATUS_KEY: &str = "demi.projectMcp.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectMcpMarker {
    launch: u32,
    digest: String,
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Default case-insensitive substring patterns for Pi rate-limit errors.
pub const DEFAULT_RATE_LIMIT_PATTERNS: &[&str] = &["429", "rate limit", "usage limit", "quota"];

/// Pi's decoded stdout records, retaining command envelopes for recorded
/// fixture replay. The driver projects these into harness-neutral output.
// Events are large ACP values but short-lived; boxing them buys nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    Event(AgentEvent),
    /// A command response, for the driver (correlated by `id`).
    Response(PiResponse),
    Settled(crate::driver::Settlement),
    Review(ReviewWitness),
    /// A submitted prompt reached the session as a user message (a queued
    /// follow-up is consumed only here, not at its `queued` response).
    Consumed(String),
    /// One model turn (an assistant message and its tool results) ended;
    /// the run may continue. The daemon may refresh session stats here.
    TurnEnded,
    /// `clear_queue` removed this queued prompt (its id) before Pi consumed it.
    Cleared(String),
    /// Correlated queue clear, returning only rows with a known sender or
    /// a native/legacy owner fallback. An ambiguous row is not owner input.
    QueueCleared {
        request_id: String,
        cleared: Vec<QueuedMessage>,
        warning: Option<String>,
    },
    QueueClearFailed {
        request_id: String,
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PiResponse {
    pub id: Option<String>,
    pub command: String,
    pub success: bool,
    pub data: Value,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    UnknownRequest(String),
    /// The response kind or value doesn't fit the open dialog.
    BadResponse(String),
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EncodeError::UnknownRequest(id) => write!(f, "no open Pi dialog {id}"),
            EncodeError::BadResponse(m) => write!(f, "bad response: {m}"),
        }
    }
}

impl std::error::Error for EncodeError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Select,
    Confirm,
    Input,
    Editor,
}

#[derive(Debug, Clone)]
struct Dialog {
    method: Method,
    options: Vec<String>,
    /// Pi resolves the dialog itself at this time, with no event.
    deadline: Option<Timestamp>,
    custom_question: Option<CustomQuestion>,
}

/// The ask-user-question RPC fallback uses a numbered select and a separate
/// input. Preview text is appended only to the select prompt.
#[derive(Debug, Clone)]
struct CustomQuestion {
    title: String,
    options: Vec<String>,
}

impl CustomQuestion {
    fn from_select(title: &str, options: &[String]) -> Option<Self> {
        let (last, regular) = options.split_last()?;
        let numbered = |i| format!("{}. ", i + 1);
        let sentinel = last.strip_prefix(&numbered(regular.len()))?;
        // Ordinary rows have descriptions; the toolkit's localized custom
        // row is the only one that does not. Don't depend on English copy.
        (!sentinel.is_empty()
            && !sentinel.contains(" — ")
            && (2..=4).contains(&regular.len())
            && regular.iter().enumerate().all(|(i, row)| {
                row.strip_prefix(&numbered(i))
                    .is_some_and(|s| s.contains(" — "))
            }))
        .then(|| Self {
            title: title.into(),
            options: options.to_vec(),
        })
    }

    fn matches(
        &self,
        method: Method,
        title: &str,
        options: &[String],
        placeholder: &Value,
    ) -> bool {
        match method {
            Method::Select => title == self.title && options == self.options,
            Method::Input => {
                let prompt = self
                    .title
                    .split_once("\n\n--- ")
                    .filter(|(_, block)| {
                        block
                            .lines()
                            .next()
                            .is_some_and(|line| line.ends_with(" preview ---"))
                    })
                    .map_or(self.title.as_str(), |(p, _)| p);
                placeholder.as_str().unwrap_or_default().is_empty()
                    && title
                        .strip_prefix(prompt)
                        .is_some_and(|rest| rest.starts_with("\n\n"))
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
struct Tool {
    name: String,
    args: Value,
    active_codemode: Option<CodemodeCall>,
}

pub struct PiCodec {
    agent_id: AgentId,
    launch: u32,
    session_id: String,
    cwd: PathBuf,
    /// The `since` of the logged `get_entries` awaiting its answer.
    hydrating: Option<Option<String>>,
    /// Assistant message being streamed.
    message: Option<String>,
    messages: u64,
    history_incomplete: bool,
    tools: HashMap<String, Tool>,
    codemode_executions: u64,
    // A reused caller ID is ambiguous until settlement: after overlapping
    // starts, one end does not establish which execution is still active.
    seen_codemodes: HashSet<String>,
    dialogs: BTreeMap<String, Dialog>,
    /// A custom-answer step expected after a recorded Pi dialog response.
    question_continuation: Option<(RequestId, Method, CustomQuestion)>,
    status: Option<(RunStatus, Option<String>)>,
    /// A private startup witness, accepted only from this codec's launch.
    project_mcp_digest: Option<String>,
    running: bool,
    /// Pi's `started` receipt arrived and its `agent_start` has not: the run
    /// exists (Pi emits `agent_settled` for it even if aborted first).
    starting: bool,
    /// The outer run, from its `started` receipt (or `agent_start`) to
    /// `agent_settled`, distinct from manual
    /// compaction and transient get_state/retry liveness samples.
    run_open: bool,
    run_generation: u64,
    pending_prompts: PendingPrompts,
    project_prompt: Option<ProjectPrompt>,
    project_reply: Option<ProjectReply>,
    project_report: Option<ProjectReport>,
    project_witness: ProjectWitness,
    wait_sources: WaitSources,
    review: review::Review,
    /// State requests written after all prompt receipts and the last run edge.
    idle_checks: HashSet<String>,
    idle_confirmed: bool,
    /// Errors held until `agent_settled` distinguishes failure from abort.
    pending_errors: Vec<String>,
    final_text: String,
    final_message_id: Option<String>,
    turn_usage: Option<UsageSnapshot>,
    /// Lowercase substring patterns supplied by config.
    rate_limit_patterns: Vec<String>,
    model: Option<String>,
    compactions: u64,
    compacting: bool,
    commands: u64,
}

fn text_of(content: &Value) -> String {
    super::text::extract(content, |block| block["type"] == "text", "\n")
}

/// Base64 image payloads above this are dropped (the block stays, with empty
/// data, so the transcript still says an image was there). Pi caps the images
/// it processes at 4.5 MB of base64.
pub const MAX_IMAGE_BASE64: usize = 6 << 20;

/// Pi `{type:"image", data, mimeType}` blocks, in order.
fn images_of(content: &Value) -> Vec<ContentBlock> {
    let Value::Array(blocks) = content else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|b| b["type"] == "image")
        .map(|b| {
            let data = b["data"].as_str().unwrap_or_default();
            let data = if data.len() > MAX_IMAGE_BASE64 {
                ""
            } else {
                data
            };
            let mime = b["mimeType"].as_str().unwrap_or("image");
            ContentBlock::Image(ImageContent::new(data, mime))
        })
        .collect()
}

/// The raw tool result without image payloads: the normalized content
/// already carries them once.
fn without_image_data(result: &Value) -> Value {
    let mut result = result.clone();
    if let Some(blocks) = result.get_mut("content").and_then(Value::as_array_mut) {
        for b in blocks.iter_mut().filter(|b| b["type"] == "image") {
            let bytes = b["data"].as_str().map_or(0, str::len);
            b["data"] = json!("");
            b["omittedBytes"] = json!(bytes);
        }
    }
    result
}

fn text_block(s: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(TextContent::new(s))
}

fn text_content(s: impl Into<String>) -> ToolCallContent {
    ToolCallContent::Content(Content::new(text_block(s)))
}

fn with_meta(m: &DemiMeta) -> Option<demi_protocol::acp::Meta> {
    let mut meta = None;
    m.write(&mut meta);
    meta
}

impl PiCodec {
    /// `session_id` scopes ACP requests; `cwd` resolves tool paths; `launch`
    /// prefixes message ids so they stay unique across relaunches.
    pub fn new(
        agent_id: AgentId,
        launch: u32,
        session_id: impl Into<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        PiCodec {
            agent_id,
            launch,
            session_id: session_id.into(),
            cwd: cwd.into(),
            hydrating: None,
            message: None,
            messages: 0,
            history_incomplete: false,
            tools: HashMap::new(),
            codemode_executions: 0,
            seen_codemodes: HashSet::new(),
            dialogs: BTreeMap::new(),
            question_continuation: None,
            status: None,
            project_mcp_digest: None,
            running: false,
            starting: false,
            run_open: false,
            run_generation: 0,
            pending_prompts: PendingPrompts::default(),
            project_prompt: None,
            project_reply: None,
            project_report: None,
            project_witness: ProjectWitness::default(),
            wait_sources: WaitSources::default(),
            review: review::Review::default(),
            idle_checks: HashSet::new(),
            idle_confirmed: false,
            pending_errors: Vec::new(),
            final_text: String::new(),
            final_message_id: None,
            turn_usage: None,
            rate_limit_patterns: DEFAULT_RATE_LIMIT_PATTERNS
                .iter()
                .map(|p| p.to_string())
                .collect(),
            model: None,
            compactions: 0,
            compacting: false,
            commands: 0,
        }
    }

    /// Replaces the default patterns with configured, case-insensitive
    /// substring matches. Empty patterns are ignored.
    pub fn set_rate_limit_patterns(&mut self, patterns: &[String]) {
        self.rate_limit_patterns = patterns
            .iter()
            .map(|pattern| pattern.to_lowercase())
            .filter(|pattern| !pattern.is_empty())
            .collect();
    }

    fn rate_limit_match<'a>(&self, errors: &'a [String]) -> Option<&'a String> {
        errors.iter().find(|error| {
            let error = error.to_lowercase();
            self.rate_limit_patterns
                .iter()
                .any(|pattern| error.contains(pattern))
        })
    }

    /// Includes work written to stdin whose agent_start has not arrived yet.
    /// The driver must not close stdin for a waiting attach in this gap.
    pub fn is_busy(&self) -> bool {
        self.running || self.starting || self.pending_prompts.awaiting_receipts()
    }

    /// An idle state sample requested after every outstanding prompt receipt.
    /// get_state alone is NOT a barrier: Pi handles RPC commands asynchronously.
    pub fn idle_confirmed(&self) -> bool {
        self.idle_confirmed
    }

    /// Native ids of dialogs that are open now.
    pub fn open_dialogs(&self) -> impl Iterator<Item = &str> {
        self.dialogs.keys().map(String::as_str)
    }

    /// The verified digest from this launch's private startup marker.
    pub fn project_mcp_digest(&self) -> Option<&str> {
        self.project_mcp_digest.as_deref()
    }

    /// `<agent>/L<launch>/<native>`: Pi dialog ids are only unique within
    /// one process, so the launch keeps relaunched agents' requests apart.
    fn request_id(&self, native: &str) -> RequestId {
        RequestId(format!("{}/L{}/{native}", self.agent_id, self.launch))
    }

    /// Expires dialogs whose Pi `timeout` has passed by `now`. Pi resolves
    /// them silently, so nothing else would close them. `decode` and
    /// `decode_input` call this with each record's time; the daemon also
    /// calls it from a timer when no record arrives.
    pub fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        self.expire_into(now, &mut out);
        events_only(out)
    }

    fn expire_into(&mut self, now: Timestamp, out: &mut Vec<Decoded>) {
        let due: Vec<String> = self
            .dialogs
            .iter()
            .filter(|(_, d)| d.deadline.is_some_and(|t| t <= now))
            .map(|(id, _)| id.clone())
            .collect();
        if !due.is_empty() {
            self.invalidate_review_input();
        }
        for native in due {
            // Pi times out silently; no correlated response proves how the
            // dialog ended or whether a late answer reached the tool.
            self.project_report = None;
            self.dialogs.remove(&native);
            self.close_dialog(&native, CloseOutcome::Expired, out);
            self.dialog_resolved(out);
        }
    }

    fn close_dialog(&self, native: &str, outcome: CloseOutcome, out: &mut Vec<Decoded>) {
        let request_id = self.request_id(native);
        Self::event(
            out,
            AgentEvent::InteractionClose {
                request_id,
                outcome,
            },
        );
    }

    /// The earliest dialog deadline, for the daemon's expiry timer.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        self.dialogs.values().filter_map(|d| d.deadline).min()
    }

    /// After a dialog closes, a blocked tool resumes.
    fn dialog_resolved(&mut self, out: &mut Vec<Decoded>) {
        if self.running && self.dialogs.is_empty() {
            self.set_status(out, RunStatus::Tool, None);
        }
    }

    /// Closes everything still open when the harness process is gone: tool
    /// calls fail and dialogs expire.
    pub fn finish(&mut self) -> Vec<AgentEvent> {
        self.invalidate_review_input();
        let mut out = Vec::new();
        self.close_tools(&mut out);
        for native in std::mem::take(&mut self.dialogs).into_keys() {
            self.close_dialog(&native, CloseOutcome::Expired, &mut out);
        }
        self.running = false;
        self.starting = false;
        self.pending_prompts = PendingPrompts::default();
        self.fence_project_context();
        self.idle_checks.clear();
        self.idle_confirmed = false;
        self.pending_errors.clear();
        events_only(out)
    }

    /// Marks unfinished tool calls failed (interrupt, crash).
    fn close_tools(&mut self, out: &mut Vec<Decoded>) {
        self.question_continuation = None;
        self.seen_codemodes.clear();
        let mut ids: Vec<String> = self.tools.drain().map(|(id, _)| id).collect();
        ids.sort();
        for id in ids {
            let fields = ToolCallUpdateFields::new().status(ToolCallStatus::Failed);
            Self::update(
                out,
                SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id, fields)),
            );
        }
    }

    /// Keep rendering history after a skipped journal record, but never
    /// confuse the now-unreliable synthetic IDs with the live stream's IDs.
    /// The skipped record could also have been a competing prompt or witness.
    pub fn history_gap(&mut self) {
        self.history_incomplete = true;
        self.invalidate_review_input();
        self.pending_prompts.fence();
        self.message = None;
        self.final_message_id = None;
        self.fence_project_context();
    }

    fn invalidate_review_input(&mut self) {
        self.pending_prompts.invalidate_review();
        self.review.invalidate_input();
    }

    fn fence_project_context(&mut self) {
        self.project_prompt = None;
        self.project_reply = None;
        self.project_report = None;
        self.project_witness.disable();
        self.wait_sources.clear();
    }

    /// Decodes one stdout record (without its LF).
    pub fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Decoded> {
        let rec = serde_json::from_slice(line)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(line).into_owned()));
        self.decode_value(rec, at)
    }

    /// Shares record handling with hydration, which already has decoded JSON.
    pub(super) fn decode_value(&mut self, rec: Value, at: Timestamp) -> Vec<Decoded> {
        let mut out = Vec::new();
        self.expire_into(at, &mut out);
        self.review.flush_boundary(&mut out);
        if rec["type"].is_string() {
            self.record(&rec, at, &mut out);
        } else {
            self.review.agent_edge(false, &mut out);
            self.pending_prompts.fence();
            self.fence_project_context();
            self.fence_codemode();
            out.push(Decoded::Event(AgentEvent::Raw(rec)));
        }
        out
    }

    /// Decodes a stdout record the shim dropped for exceeding its 8 MiB cap,
    /// from its first bytes. An `agent_end` (Pi writes `type` first) is
    /// skipped: it repeats the run's messages, which were already streamed,
    /// and `agent_settled` ends the turn. Anything else becomes a warning.
    pub fn decode_oversized(&mut self, head: &[u8], bytes: u64, at: Timestamp) -> Vec<Decoded> {
        self.fence_project_context();
        self.fence_codemode();
        let mut out = Vec::new();
        self.expire_into(at, &mut out);
        self.pending_prompts.invalidate_review();
        self.review.agent_edge(false, &mut out);
        if !head.starts_with(br#"{"type":"agent_end""#) {
            self.pending_prompts.fence();
            let head = String::from_utf8_lossy(&head[..head.len().min(200)]);
            let desc = format!("{bytes} bytes, over the {RECORD_CAP_LABEL} cap; it began: {head}");
            Self::notice(
                &mut out,
                NoticeSeverity::Warning,
                "dropped an oversized Pi record",
                Some(desc),
            );
        }
        out
    }

    /// Decodes one stdin line the shim wrote (an `i` record). Answers and
    /// cancels close their dialogs here, at the exact point in the log where
    /// Pi received them. Unparseable input is ignored: Demi wrote it.
    pub fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        self.expire_into(at, &mut out);
        let Ok(r) = serde_json::from_slice::<Value>(line) else {
            self.invalidate_review_input();
            self.pending_prompts.fence();
            self.fence_project_context();
            return events_only(out);
        };
        if !review::safe_input(&r) {
            self.invalidate_review_input();
        }
        if r["type"] == wire::GET_ENTRIES {
            self.hydrating = Some(r["since"].as_str().map(str::to_owned));
        }
        let had_project_prompt = self.project_prompt.is_some();
        if !project_result::read_only(&r["type"]) {
            // Any competing input, including an identical owner send or a
            // clear/abort, makes the proof fail open. Leave legacy accounting alone.
            self.project_prompt = None;
            self.project_reply = None;
            let dialog = r["id"].as_str().and_then(|id| self.dialogs.get(id));
            ProjectReport::input(&mut self.project_report, &r, dialog);
        }
        // Keep allocating past every id already sent, even after a restart.
        if let Some(n) = r["id"]
            .as_str()
            .and_then(|id| id.strip_prefix('d'))
            .and_then(|n| n.parse::<u64>().ok())
        {
            self.commands = self.commands.max(n);
        }
        if r["type"] == wire::PROMPT
            && let Some(id) = r["id"].as_str()
        {
            self.idle_confirmed = false;
            self.idle_checks.clear();
            if !had_project_prompt
                && !self.run_open
                && !self.is_busy()
                && self.pending_prompts.is_empty()
            {
                self.project_prompt = ProjectPrompt::from_input(
                    &self.agent_id,
                    &r,
                    id,
                    &self.project_witness,
                    self.hydrating.is_some(),
                );
            }
            self.pending_prompts.input(&r, id);
        }
        if r["type"] == wire::CLEAR_QUEUE
            && let Some(id) = r["id"].as_str()
        {
            self.pending_prompts.clear_input(id);
        }
        if r["type"] == wire::GET_STATE
            && !self.pending_prompts.awaiting_receipts()
            && let Some(id) = r["id"].as_str()
        {
            self.idle_checks.insert(id.to_owned());
        }
        if r["type"] == wire::EXTENSION_UI_RESPONSE
            && let Some(native) = r["id"].as_str()
            && let Some(dialog) = self.dialogs.remove(native)
        {
            if let Some(question) = dialog.custom_question {
                let next = match dialog.method {
                    Method::Select
                        if question
                            .options
                            .last()
                            .is_some_and(|option| r["value"] == *option) =>
                    {
                        Some(Method::Input)
                    }
                    Method::Input
                        if r["cancelled"] == true
                            || r["value"].as_str().is_some_and(|s| s.trim().is_empty()) =>
                    {
                        Some(Method::Select)
                    }
                    _ => None,
                };
                self.question_continuation =
                    next.map(|method| (self.request_id(native), method, question));
            }
            let outcome = if r["cancelled"] == true {
                CloseOutcome::Cancelled
            } else {
                CloseOutcome::Answered
            };
            self.close_dialog(native, outcome, &mut out);
            self.dialog_resolved(&mut out);
        }
        events_only(out)
    }

    fn event(out: &mut Vec<Decoded>, e: AgentEvent) {
        out.push(Decoded::Event(e));
    }

    fn update(out: &mut Vec<Decoded>, u: SessionUpdate) {
        out.push(Decoded::Event(AgentEvent::Update(u)));
    }

    fn set_status(&mut self, out: &mut Vec<Decoded>, status: RunStatus, detail: Option<String>) {
        let next = (status, detail);
        if self.status.as_ref() != Some(&next) {
            self.status = Some(next.clone());
            Self::event(
                out,
                AgentEvent::Status {
                    status: next.0,
                    detail: next.1,
                },
            );
        }
    }

    fn notice(
        out: &mut Vec<Decoded>,
        severity: NoticeSeverity,
        title: impl Into<String>,
        description: Option<String>,
    ) {
        Self::update(
            out,
            SessionUpdate::Notice(Notice::new(severity, title).description(description)),
        );
    }

    fn record(&mut self, r: &Value, at: Timestamp, out: &mut Vec<Decoded>) {
        if self.review.marker(r, out) {
            return;
        }
        if r["type"] == "extension_ui_request" && r["statusKey"] == PROJECT_MCP_STATUS_KEY {
            if r["method"] == "setStatus"
                && let Some(text) = r["statusText"].as_str()
                && let Ok(marker) = serde_json::from_str::<ProjectMcpMarker>(text)
                && marker.launch != 0
                && marker.launch == self.launch
                && is_sha256_hex(&marker.digest)
            {
                self.project_mcp_digest = Some(marker.digest);
            }
            return;
        }
        if self
            .project_witness
            .marker(r, &mut self.project_prompt, &mut self.project_reply)
        {
            self.wait_sources.clear();
            ProjectReport::origin_marker(&mut self.project_report, self.project_witness.settling());
            return;
        }
        if ProjectReport::marker(
            &mut self.project_report,
            r,
            &self.agent_id,
            self.project_witness.running_identity(),
        ) {
            // A terminal report marker cannot belong to a pending opening.
            self.project_prompt
                .take_if(|p| p.report_path.reject_exception());
            return;
        }
        self.project_witness
            .native_edge(r, &mut self.project_prompt, &mut self.project_reply);
        if self
            .wait_sources
            .marker(r, &self.agent_id, self.project_witness.running())
        {
            self.project_prompt
                .take_if(|p| p.report_path.reject_exception());
            if let Some(report) = &mut self.project_report {
                report.unverified_waits += 1;
            }
            return;
        }
        let wait_source = self.wait_sources.observe(r, self.project_witness.running());
        if wait_source.is_some()
            && let Some(report) = &mut self.project_report
        {
            report.unverified_waits = report.unverified_waits.saturating_sub(1);
        }
        // A user end is checked after the pending-prompt decoder so the
        // report can require consumption from this exact stream record.
        if !(r["type"] == "agent_settled"
            || r["type"] == "message_end" && r["message"]["role"] == "user")
        {
            ProjectReport::observe(
                &mut self.project_report,
                r,
                self.message.as_deref(),
                &self.final_text,
            );
        }
        let project_opening = ProjectPrompt::observe(&mut self.project_prompt, r);
        let project_reply = ProjectReply::observe(
            &mut self.project_reply,
            r,
            self.message.as_deref(),
            wait_source.as_ref(),
        );
        let s = |k: &str| r[k].as_str();
        match s("type").unwrap_or_default() {
            "agent_start" => {
                self.review.agent_edge(true, out);
                self.wait_sources.clear();
                self.open_run();
                self.idle_confirmed = false;
                self.idle_checks.clear();
                if !self.running {
                    self.pending_prompts.opening();
                    self.final_text.clear();
                    self.final_message_id = None;
                    self.message = None;
                    self.turn_usage = None;
                }
                self.running = true;
                self.starting = false;
                self.set_status(out, RunStatus::Thinking, None);
            }
            "agent_end" => {
                // Pi drops its nested execution scopes here, even before a retry.
                self.fence_codemode();
                if r["willRetry"] == true {
                    self.pending_prompts.invalidate_review();
                }
                self.review.agent_edge(false, out);
            }
            "agent_settled" => {
                self.review.agent_edge(false, out);
                self.agent_settled(r, at, out);
            }
            "message_start" => self.message_start(&r["message"], out),
            "message_end" => self.message_end(&r["message"], project_opening, out),
            "message_update" => self.message_update(&r["assistantMessageEvent"], out),
            "tool_execution_start" => self.tool_start(r, out),
            "tool_execution_update" => self.tool_update(r, out),
            "tool_execution_end" => self.tool_end(r, wait_source, out),
            "compaction_start" => {
                self.pending_prompts.invalidate_review();
                self.review.boundary(out);
                self.compacting = true;
                self.idle_confirmed = false;
                self.compactions += 1;
                let id = format!("c{}", self.compactions);
                Self::update(
                    out,
                    SessionUpdate::CompactionUpdate(CompactionUpdate::new(
                        id,
                        CompactionStatus::InProgress,
                    )),
                );
                self.set_status(out, RunStatus::Compacting, s("reason").map(str::to_owned));
            }
            "compaction_end" => {
                self.pending_prompts.invalidate_review();
                self.review.boundary(out);
                self.compaction_end(r, out);
            }
            "auto_retry_start" => {
                self.pending_prompts.invalidate_review();
                self.review.boundary(out);
                // The failed attempt is being retried, so it isn't the outcome.
                self.pending_errors.clear();
                let detail = s("errorMessage").map(str::to_owned);
                self.set_status(out, RunStatus::Retrying, detail);
            }
            "auto_retry_end" => {
                self.pending_prompts.invalidate_review();
                self.review.boundary(out);
                if r["success"].as_bool() == Some(true) {
                    self.set_status(out, RunStatus::Thinking, None);
                } else {
                    let error = s("finalError").unwrap_or("retries exhausted").to_owned();
                    self.add_error(error.clone());
                    // Hold the notice until agent_settled: this may be an
                    // abort during retry backoff, and the assistant error
                    // may carry the same finalError.
                    self.set_status(out, RunStatus::Error, Some(error));
                }
            }
            "extension_error" => {
                self.pending_prompts.invalidate_review();
                self.review.boundary(out);
                let title = format!("extension error in {}", s("event").unwrap_or("?"));
                let desc = format!(
                    "{}: {}",
                    s("extensionPath").unwrap_or("?"),
                    s("error").unwrap_or("")
                );
                Self::notice(out, NoticeSeverity::Error, title, Some(desc));
            }
            "session_info_changed" => {
                let info = SessionInfoUpdate::new().title(s("name").map(str::to_owned));
                Self::update(out, SessionUpdate::SessionInfoUpdate(info));
            }
            "extension_ui_request" => self.ui_request(r, at, out),
            "response" => {
                let was_starting = self.starting;
                let cleared = self.response_bookkeeping(r, out);
                self.response(r, at, out);
                if self.starting && !was_starting {
                    self.set_status(out, RunStatus::Thinking, None);
                }
                if let Some(cleared) = cleared {
                    out.push(cleared);
                }
            }
            // The whole current queue, shown above the input. Texts Demi
            // queued carry their origin so its own pushes are labelled.
            "queue_update" => {
                let (queue, malformed) = self.pending_prompts.snapshot(r);
                if malformed {
                    self.review.boundary(out);
                }
                Self::event(out, AgentEvent::Queue(queue));
            }
            // Known records with nothing to show: run/turn edges, config changes.
            "turn_end" => {
                self.review.turn_edge(out);
                self.pending_prompts.turn_end();
                out.push(Decoded::TurnEnded);
            }
            "turn_start" => self.review.turn_edge(out),
            "entry_appended" => {
                // Pi 1.10 also commits model context from boundary drafts
                // without emitting message or compaction stream edges.
                if !project_report::non_context_entry(r) {
                    if r["entry"]["type"] != "custom_message" {
                        self.pending_prompts.invalidate_review();
                    }
                    self.review.boundary(out);
                }
            }
            "thinking_level_changed"
            | "bash_execution_update"
            | "summarization_retry_scheduled"
            | "summarization_retry_attempt_start"
            | "summarization_retry_finished" => {}
            _ => {
                self.pending_prompts.invalidate_review();
                self.review.boundary(out);
                Self::event(out, AgentEvent::Raw(r.clone()));
            }
        }
        // Append after legacy settlement output, preserving those events'
        // journal cursor indices when replaying across an upgrade.
        if let Some((id, context)) = project_reply {
            let chunk = ContentChunk::new(text_block(""))
                .message_id(MessageId::new(id))
                .meta(with_meta(&DemiMeta {
                    project_reply_to: Some(context),
                    ..Default::default()
                }));
            Self::update(out, SessionUpdate::AgentMessageChunk(chunk));
        }
    }

    /// Starts the outer run once, at its `started` receipt or `agent_start`.
    fn open_run(&mut self) {
        if !self.run_open {
            self.run_generation = self.run_generation.wrapping_add(1);
            self.run_open = true;
        }
    }

    fn agent_settled(&mut self, r: &Value, at: Timestamp, out: &mut Vec<Decoded>) {
        let run_open = std::mem::take(&mut self.run_open);
        self.idle_confirmed = false;
        self.running = false;
        self.starting = false;
        self.idle_checks.clear();
        self.pending_prompts.settled(r["aborted"] == false);
        // Settlements have no prompt id: another prompt can still be
        // awaiting input/auth preflight, outside this settled run.
        let aborted = r["aborted"].as_bool().unwrap_or(false);
        let errors = std::mem::take(&mut self.pending_errors);
        self.close_tools(out);
        let rate_limit_error = if aborted {
            None
        } else {
            self.rate_limit_match(&errors).cloned()
        };
        let status = if aborted {
            TurnStatus::Aborted
        } else if rate_limit_error.is_some() {
            TurnStatus::RateLimited
        } else if !errors.is_empty() {
            TurnStatus::Error
        } else {
            TurnStatus::Done
        };
        let error = match status {
            TurnStatus::RateLimited => rate_limit_error.clone(),
            TurnStatus::Error => Some(errors.join("\n")),
            _ => None,
        };
        let witnessed_status = (run_open && r["aborted"].is_boolean()).then_some(&status);
        let report = ProjectReport::settle(
            &mut self.project_report,
            witnessed_status,
            &mut self.final_message_id,
            &mut self.final_text,
        );
        out.push(Decoded::Settled(crate::driver::Settlement {
            report,
            text: std::mem::take(&mut self.final_text),
            source_message_id: self.final_message_id.take(),
            status,
            error,
            usage: self.turn_usage.take().map(|mut u| {
                u.at = at;
                u
            }),
        }));
        if aborted {
            self.set_status(
                out,
                RunStatus::Idle,
                Some(RunStatus::INTERRUPTED_DETAIL.into()),
            );
        } else if let Some(error) = rate_limit_error {
            // The status goes first so observers classify the alert by it,
            // never by this notice's title.
            self.set_status(out, RunStatus::RateLimited, Some(error.clone()));
            Self::notice(out, NoticeSeverity::Error, "rate limited", Some(error));
        } else {
            if let Some(error) = errors.first() {
                Self::notice(
                    out,
                    NoticeSeverity::Error,
                    "turn failed",
                    Some(error.clone()),
                );
            }
            self.set_status(out, RunStatus::Idle, None);
        }
    }

    /// Correlated-response state. A `clear_queue` response returns what it
    /// cleared, emitted after the response itself.
    fn response_bookkeeping(&mut self, r: &Value, out: &mut Vec<Decoded>) -> Option<Decoded> {
        if r["command"] == wire::GET_STATE {
            self.idle_confirmed = r["id"]
                .as_str()
                .is_some_and(|id| self.idle_checks.remove(id))
                && !self.pending_prompts.awaiting_receipts()
                && r["success"] == true
                && r["data"]["isStreaming"] == false
                && r["data"]["isCompacting"] != true
                && r["data"]["pendingMessageCount"].as_u64().unwrap_or(0) == 0;
            if self.idle_confirmed {
                self.review.agent_edge(false, out);
                self.running = false;
                self.starting = false;
                if r["data"]["pendingMessageCount"].as_u64() == Some(0) {
                    self.pending_prompts.confirm_empty();
                }
            }
        }
        if r["command"] == wire::PROMPT {
            let opening_in_progress = self.pending_prompts.opening_user_for(r["id"].as_str());
            let known = self.pending_prompts.receipt(r, out);
            self.review
                .prompt_response(r, known, opening_in_progress, out);
            if known {
                // Both acceptance (started/queued/handled) and rejection
                // resolve preflight. Neither proves the whole session idle.
                self.idle_confirmed = false;
                self.idle_checks.clear();
                // `started` means the run exists: report it now rather than at
                // `agent_start`, which follows once Pi's request is under way.
                if r["success"] == true && r["data"]["disposition"] == "started" && !self.running {
                    self.starting = true;
                    self.open_run();
                }
            }
        }
        if r["command"] == wire::CLEAR_QUEUE {
            return self.pending_prompts.clear_response(r, out);
        }
        None
    }

    fn next_message_id(&mut self, role: char) -> String {
        self.messages += 1;
        let prefix = if self.history_incomplete { "gap:" } else { "" };
        format!("{prefix}L{}{role}{}", self.launch, self.messages)
    }

    fn message_start(&mut self, m: &Value, out: &mut Vec<Decoded>) {
        if m["role"] == "user" {
            self.review.user_start(m, out);
            self.pending_prompts.user_start(text_of(&m["content"]), out);
        } else {
            if !matches!(m["role"].as_str(), Some("assistant" | "toolResult")) {
                self.review.boundary(out);
            }
            self.pending_prompts.run_edge();
        }
        if m["role"] == "assistant" {
            self.pending_prompts.assistant_start();
            self.message = Some(self.next_message_id('m'));
            if let (Some(p), Some(id)) = (m["provider"].as_str(), m["model"].as_str()) {
                self.model = Some(format!("{p}/{id}"));
            }
        }
    }

    fn message_end(
        &mut self,
        m: &Value,
        project_opening: Option<ProjectOpening>,
        out: &mut Vec<Decoded>,
    ) {
        match m["role"].as_str() {
            // User messages are emitted once, complete, from message_end.
            Some("user") => {
                let id = self.next_message_id('u');
                let text = text_of(&m["content"]);
                let start = out.len();
                let finalized = self.review.finalized_user(m);
                let user = self.pending_prompts.user_end(&text, finalized, out);
                ProjectReport::user_end(&mut self.project_report, m, &out[start..]);
                self.review.user_end(user.review, out);
                let (origin, attachment_prompt_excerpt) = user.attribution.unwrap_or_default();
                let (project_result, legacy_topic, notice) = project_opening
                    .map(|opening| {
                        let sources = (
                            opening.provenance.clone(),
                            opening.legacy_topic.clone(),
                            opening.notice.clone(),
                        );
                        if self.dialogs.is_empty() {
                            self.project_report = ProjectReport::from_opening(&opening, m);
                        }
                        // A prior topic opening can corroborate an existing
                        // history key, never a new reply (even through wait).
                        if opening.legacy_topic.is_none() && !opening.report_path.report_only() {
                            self.project_reply =
                                Some(ProjectReply::from_opening(opening, m, id.clone()));
                        }
                        sources
                    })
                    .unwrap_or_default();
                let message_id = MessageId::new(id);
                let origin = if legacy_topic.is_some() {
                    Some(Origin::Human)
                } else {
                    origin
                };
                let mut meta = DemiMeta {
                    origin,
                    attachment_prompt_excerpt,
                    project_result,
                    coordination_notice: notice.filter(|_| origin == Some(Origin::Demi)),
                    ..Default::default()
                };
                if let Some(link) = legacy_topic {
                    meta.set_topic_link(link);
                }
                let chunk = ContentChunk::new(text_block(text))
                    .message_id(message_id.clone())
                    .meta(with_meta(&meta));
                Self::update(out, SessionUpdate::UserMessageChunk(chunk));
                // Attached images follow the text as their own entries.
                for image in images_of(&m["content"]) {
                    let chunk = ContentChunk::new(image).message_id(message_id.clone());
                    Self::update(out, SessionUpdate::UserMessageChunk(chunk));
                }
            }
            Some("assistant") => {
                self.final_text = text_of(&m["content"]);
                if m["usage"].is_object() {
                    let u = &m["usage"];
                    let total = self.turn_usage.get_or_insert(UsageSnapshot {
                        input: 0,
                        output: 0,
                        cache_read: 0,
                        cache_write: 0,
                        cost_usd: None,
                        context: None,
                        model: self.model.clone(),
                        at: Timestamp(0),
                    });
                    total.input += u["input"].as_u64().unwrap_or(0);
                    total.output += u["output"].as_u64().unwrap_or(0);
                    total.cache_read += u["cacheRead"].as_u64().unwrap_or(0);
                    total.cache_write += u["cacheWrite"].as_u64().unwrap_or(0);
                    if let Some(cost) = u["cost"]["total"].as_f64() {
                        total.cost_usd = Some(total.cost_usd.unwrap_or(0.0) + cost);
                    }
                }
                if matches!(m["stopReason"].as_str(), Some("error" | "aborted")) {
                    self.review.boundary(out);
                    self.pending_prompts.invalidate_review();
                }
                if m["stopReason"] == "error" {
                    let error = m["errorMessage"]
                        .as_str()
                        .unwrap_or("provider error")
                        .to_owned();
                    self.add_error(error);
                }
                self.final_message_id = self.message.take().filter(|_| !self.history_incomplete);
            }
            Some("toolResult") => {}
            // The session's system prompt and extension messages are not
            // transcript text, but they are still competing model context.
            _ => self.review.boundary(out),
        }
    }

    fn add_error(&mut self, error: String) {
        if !self.pending_errors.contains(&error) {
            self.pending_errors.push(error);
        }
    }

    fn message_update(&mut self, e: &Value, out: &mut Vec<Decoded>) {
        let msg = self.message.clone().map(MessageId::new);
        match e["type"].as_str().unwrap_or_default() {
            kind @ ("text_delta" | "thinking_delta") => {
                let chunk = ContentChunk::new(text_block(e["delta"].as_str().unwrap_or("")))
                    .message_id(msg);
                let update = if kind == "text_delta" {
                    SessionUpdate::AgentMessageChunk(chunk)
                } else {
                    SessionUpdate::AgentThoughtChunk(chunk)
                };
                Self::update(out, update);
                self.set_status(out, RunStatus::Thinking, None);
            }
            "toolcall_start" => {
                let id = e["id"].as_str().unwrap_or_default().to_owned();
                let name = e["toolName"].as_str().unwrap_or("tool").to_owned();
                // Arguments are still streaming: title with the bare name.
                let desc = describe_pi(&name, &Value::Null, &self.cwd);
                let meta = DemiMeta {
                    tool_kind: desc.extra,
                    tool_title_has_metadata: (classify_pi(&name) == Some(Class::Dispatch))
                        .then_some(true),
                    ..Default::default()
                };
                let call = ToolCall::new(id.clone(), name.clone())
                    .name(name.clone())
                    .kind(desc.kind)
                    .status(ToolCallStatus::Pending)
                    .meta(with_meta(&meta));
                if name == "codemode" && self.tools.contains_key(&id) {
                    self.seen_codemodes.insert(id.clone());
                }
                self.tools.insert(
                    id,
                    Tool {
                        name,
                        args: Value::Null,
                        active_codemode: None,
                    },
                );
                Self::update(out, SessionUpdate::ToolCall(call));
            }
            "toolcall_end" => {
                let call = &e["toolCall"];
                let id = call["id"].as_str().unwrap_or_default().to_owned();
                let args = call["arguments"].clone();
                self.tool_args(
                    &id,
                    call["name"].as_str(),
                    args,
                    ToolCallStatus::Pending,
                    None,
                    out,
                );
            }
            // Argument deltas and block edges carry nothing the final
            // toolcall_end/message_end don't.
            _ => {}
        }
    }

    /// Records the tool's arguments and emits title, locations and diffs.
    fn tool_args(
        &mut self,
        id: &str,
        name: Option<&str>,
        args: Value,
        status: ToolCallStatus,
        codemode: Option<CodemodeRole>,
        out: &mut Vec<Decoded>,
    ) {
        let tool = self.tools.entry(id.to_owned()).or_insert_with(|| Tool {
            name: name.unwrap_or("tool").to_owned(),
            args: Value::Null,
            active_codemode: None,
        });
        tool.active_codemode = match codemode {
            Some(CodemodeRole::Parent(call)) => Some(call),
            _ => None,
        };
        tool.args = args.clone();
        let desc = describe_pi(&tool.name, &args, &self.cwd);
        let mut fields = ToolCallUpdateFields::new()
            .kind(desc.kind)
            .status(status)
            .title(desc.title)
            .locations(desc.locations)
            .raw_input(args.clone());
        let diffs = edit_diffs(&tool.name, &args, &self.cwd);
        if !diffs.is_empty() {
            fields = fields.content(diffs);
        }
        let mut update = ToolCallUpdate::new(id.to_owned(), fields);
        if codemode.is_some() {
            update.meta = with_meta(&DemiMeta {
                codemode,
                ..Default::default()
            });
        }
        Self::update(out, SessionUpdate::ToolCallUpdate(update));
    }

    fn fence_codemode(&mut self) {
        for tool in self.tools.values_mut() {
            tool.active_codemode = None;
        }
    }

    // Pi gives each nested execution its immediate caller's exact ID. Do
    // not infer it from the child ID, tool title or the session's flattened
    // nestedCalls summary. Only active, top-level codemode executions qualify.
    fn codemode_role(&mut self, id: &str, r: &Value) -> Option<CodemodeRole> {
        if self.history_incomplete || id.trim().is_empty() {
            return None;
        }
        let name = r["toolName"].as_str().filter(|s| !s.trim().is_empty())?;
        if let Some(parent) = r.get("parentToolCallId") {
            let call = self.tools.get(parent.as_str()?)?.active_codemode?;
            return (!self.tools.contains_key(id)).then_some(CodemodeRole::Child(call));
        }
        if name != "codemode"
            || self.tools.get(id).is_some_and(|tool| tool.name != name)
            || !self.seen_codemodes.insert(id.to_owned())
        {
            return None;
        }
        self.codemode_executions += 1;
        Some(CodemodeRole::Parent(CodemodeCall {
            launch: self.launch,
            execution: self.codemode_executions,
        }))
    }

    fn tool_start(&mut self, r: &Value, out: &mut Vec<Decoded>) {
        let id = r["toolCallId"].as_str().unwrap_or_default().to_owned();
        let codemode = self.codemode_role(&id, r);
        self.tool_args(
            &id,
            r["toolName"].as_str(),
            r["args"].clone(),
            ToolCallStatus::InProgress,
            codemode,
            out,
        );
        self.set_status(
            out,
            RunStatus::Tool,
            r["toolName"].as_str().map(str::to_owned),
        );
    }

    fn tool_update(&mut self, r: &Value, out: &mut Vec<Decoded>) {
        let id = r["toolCallId"].as_str().unwrap_or_default().to_owned();
        let text = text_of(&r["partialResult"]["content"]);
        if text.is_empty() {
            return;
        }
        let fields = ToolCallUpdateFields::new().content(vec![text_content(text)]);
        Self::update(
            out,
            SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id, fields)),
        );
    }

    fn tool_end(
        &mut self,
        r: &Value,
        wait_source: Option<ProjectReplyContext>,
        out: &mut Vec<Decoded>,
    ) {
        let id = r["toolCallId"].as_str().unwrap_or_default().to_owned();
        let failed = r["isError"].as_bool().unwrap_or(false);
        let result = &r["result"];
        let tool = self.tools.remove(&id);
        if tool
            .as_ref()
            .is_some_and(|tool| tool.name == "ask_user_question")
        {
            self.question_continuation = None;
        }
        let diffs = tool
            .as_ref()
            .map(|t| edit_diffs(&t.name, &t.args, &self.cwd))
            .unwrap_or_default();
        let content = if !failed && !diffs.is_empty() {
            diffs
        } else {
            let text = text_of(&result["content"]);
            let mut content = if text.is_empty() {
                Vec::new()
            } else {
                vec![text_content(text)]
            };
            content.extend(
                images_of(&result["content"])
                    .into_iter()
                    .map(|i| ToolCallContent::Content(Content::new(i))),
            );
            content
        };
        let status = if failed {
            ToolCallStatus::Failed
        } else {
            ToolCallStatus::Completed
        };
        let mut fields = ToolCallUpdateFields::new()
            .status(status)
            .content(content)
            .raw_output(without_image_data(result));
        let class = tool
            .as_ref()
            .map(|t| t.name.as_str())
            .or_else(|| r["toolName"].as_str())
            .and_then(classify_pi);
        if !failed
            && class == Some(Class::Dispatch)
            && let Some(title) = pi_dispatch_result_title(result)
        {
            fields = fields.title(title);
        }
        let update = ToolCallUpdate::new(id, fields).meta(with_meta(&DemiMeta {
            project_result: wait_source.map(|source| source.project),
            ..Default::default()
        }));
        Self::update(out, SessionUpdate::ToolCallUpdate(update));
        if self.running {
            self.set_status(out, RunStatus::Thinking, None);
        }
    }

    fn compaction_end(&mut self, r: &Value, out: &mut Vec<Decoded>) {
        self.compacting = false;
        if r["willRetry"].as_bool() == Some(true) {
            // Overflow recovery: the failed prompt is retried after compaction.
            self.pending_errors.clear();
        }
        let id = format!("c{}", self.compactions.max(1));
        let update = if r["aborted"].as_bool() == Some(true) {
            CompactionUpdate::new(id, CompactionStatus::Cancelled)
        } else if let Some(summary) = r["result"]["summary"].as_str() {
            CompactionUpdate::new(id, CompactionStatus::Completed)
                .summary(vec![text_block(summary)])
        } else {
            let e = r["errorMessage"]
                .as_str()
                .unwrap_or("compaction failed")
                .to_owned();
            CompactionUpdate::new(id, CompactionStatus::Failed).error(e)
        };
        Self::update(out, SessionUpdate::CompactionUpdate(update));
        let next = if self.running {
            RunStatus::Thinking
        } else {
            RunStatus::Idle
        };
        self.set_status(out, next, None);
    }

    fn ui_request(&mut self, r: &Value, at: Timestamp, out: &mut Vec<Decoded>) {
        let s = |k: &str| r[k].as_str();
        let native = s("id").unwrap_or_default().to_owned();
        let method = match s("method").unwrap_or_default() {
            "select" => Method::Select,
            "confirm" => Method::Confirm,
            "input" => Method::Input,
            "editor" => Method::Editor,
            "notify" => {
                let severity = match s("notifyType") {
                    Some("warning") => NoticeSeverity::Warning,
                    Some("error") => NoticeSeverity::Error,
                    _ => NoticeSeverity::Info,
                };
                return Self::notice(out, severity, s("message").unwrap_or(""), None);
            }
            "setStatus" => {
                let key = s("statusKey").unwrap_or_default().to_owned();
                let text = s("statusText").filter(|t| !t.is_empty()).map(str::to_owned);
                return Self::event(out, AgentEvent::StatusLine { key, text });
            }
            "setWidget" => {
                let key = s("widgetKey").unwrap_or_default().to_owned();
                let lines = r["widgetLines"].as_array().map(|ls| {
                    ls.iter()
                        .map(|l| l.as_str().unwrap_or_default().to_owned())
                        .collect()
                });
                let placement = if s("widgetPlacement") == Some("belowEditor") {
                    WidgetPlacement::BelowEditor
                } else {
                    WidgetPlacement::AboveEditor
                };
                return Self::event(
                    out,
                    AgentEvent::Widget {
                        key,
                        lines,
                        placement,
                    },
                );
            }
            // Terminal title and input-box prefill have no Demi surface.
            "setTitle" | "set_editor_text" => return,
            _ => return Self::event(out, AgentEvent::Raw(r.clone())),
        };
        let title = s("title").unwrap_or_default();
        let options: Vec<String> = r["options"]
            .as_array()
            .map(|o| {
                o.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let (message, schema) = match method {
            Method::Select => (
                title.to_owned(),
                ElicitationSchema::new().property(
                    ANSWER,
                    StringPropertySchema::new().enum_values(options.clone()),
                    true,
                ),
            ),
            Method::Confirm => {
                let message = match s("message") {
                    Some(m) if !m.is_empty() => format!("{title}\n\n{m}"),
                    _ => title.to_owned(),
                };
                (
                    message,
                    ElicitationSchema::new().property(ANSWER, BooleanPropertySchema::new(), true),
                )
            }
            Method::Input => {
                let p = StringPropertySchema::new().description(
                    s("placeholder")
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned),
                );
                (
                    title.to_owned(),
                    ElicitationSchema::new().property(ANSWER, p, true),
                )
            }
            Method::Editor => {
                let p = StringPropertySchema::new().default_value(s("prefill").map(str::to_owned));
                (
                    title.to_owned(),
                    ElicitationSchema::new().property(ANSWER, p, true),
                )
            }
        };
        let continuation = self
            .question_continuation
            .take()
            .filter(|(_, expected, question)| {
                *expected == method && question.matches(method, title, &options, &r["placeholder"])
            });
        let (continues_request, custom_question) = match continuation {
            Some((id, _, question)) => (Some(id), Some(question)),
            None => (
                None,
                (method == Method::Select
                    && self
                        .tools
                        .values()
                        .any(|tool| tool.name == "ask_user_question"))
                .then(|| CustomQuestion::from_select(title, &options))
                .flatten(),
            ),
        };
        let meta = DemiMeta {
            multiline: (method == Method::Editor).then_some(true),
            timeout_ms: r["timeout"].as_u64(),
            custom_answer_option: custom_question
                .as_ref()
                .filter(|_| method == Method::Select)
                .and_then(|question| question.options.last().cloned()),
            continues_request,
            ..Default::default()
        };
        let scope = ElicitationSessionScope::new(self.session_id.clone());
        let request =
            CreateElicitationRequest::new(ElicitationFormMode::new(scope, schema), message)
                .meta(with_meta(&meta));
        let deadline = r["timeout"].as_u64().map(|ms| Timestamp(at.0 + ms));
        self.dialogs.insert(
            native.clone(),
            Dialog {
                method,
                options,
                deadline,
                custom_question,
            },
        );
        Self::event(
            out,
            AgentEvent::InteractionOpen(InteractionRequest {
                id: self.request_id(&native),
                agent_id: self.agent_id.clone(),
                created_at: at,
                native_id: native,
                body: RequestBody::Elicitation(request),
            }),
        );
        self.set_status(out, RunStatus::WaitingInput, None);
    }

    fn response(&mut self, r: &Value, at: Timestamp, out: &mut Vec<Decoded>) {
        let resp = PiResponse {
            id: r["id"].as_str().map(str::to_owned),
            command: r["command"].as_str().unwrap_or_default().to_owned(),
            success: r["success"].as_bool().unwrap_or(false),
            data: r["data"].clone(),
            error: r["error"].as_str().map(str::to_owned),
        };
        if resp.success && resp.command == wire::GET_SESSION_STATS {
            // Malformed stats count as empty: the usage line is display-only.
            let stats = PiSessionStats::deserialize(&resp.data).unwrap_or_default();
            Self::event(out, AgentEvent::Usage(stats.usage(self.model.clone(), at)));
        }
        if !resp.success {
            let title = format!("pi rejected {}", resp.command);
            Self::notice(out, NoticeSeverity::Warning, title, resp.error.clone());
        }
        out.push(Decoded::Response(resp));
    }

    fn next_id(&mut self) -> String {
        self.commands += 1;
        format!("d{}", self.commands)
    }

    /// Encodes a command as stdin lines (no LF; ids are `d<n>`) plus ids for
    /// RPC lines with correlated responses. Only the id counter changes; what
    /// the lines do (closing dialogs) takes effect when they are decoded back
    /// from the log with `decode_input`. The ids are collected here so the daemon stays Pi-agnostic.
    pub fn encode_with_responses(
        &mut self,
        cmd: &HarnessCommand,
    ) -> Result<crate::driver::EncodedCommand, EncodeError> {
        let values: Vec<Value> = match cmd {
            // Always `prompt`: Pi ignores streamingBehavior when idle and
            // rejects a busy prompt without it. `steer`/`follow_up` on an
            // idle agent only queue (S3).
            HarnessCommand::Send { text, mode, origin } => {
                vec![self.prompt(text, *mode, *origin, DemiMeta::default())]
            }
            HarnessCommand::SendIdle {
                text,
                origin,
                attachment_prompt_excerpt,
            } => {
                let mut prompt = self.prompt(
                    text,
                    SendMode::Auto,
                    *origin,
                    DemiMeta {
                        attachment_prompt_excerpt: Some(attachment_prompt_excerpt.clone()),
                        ..Default::default()
                    },
                );
                prompt.as_object_mut().unwrap().remove("streamingBehavior");
                vec![prompt]
            }
            HarnessCommand::DeliverProjectResult { text, provenance } => {
                vec![self.prompt(
                    text,
                    SendMode::FollowUp,
                    Origin::Demi,
                    DemiMeta {
                        project_result: Some(provenance.clone()),
                        ..Default::default()
                    },
                )]
            }
            HarnessCommand::DeliverCoordinationNotice { text, notice } => {
                vec![self.prompt(
                    text,
                    SendMode::FollowUp,
                    Origin::Demi,
                    DemiMeta {
                        coordination_notice: Some(notice.clone()),
                        ..Default::default()
                    },
                )]
            }
            // `abort` neither cancels a pending dialog nor runs queued
            // follow-ups, so cancel dialogs and clear the queue first.
            HarnessCommand::Interrupt => {
                let mut v: Vec<Value> = self
                    .dialogs
                    .keys()
                    .map(|native| {
                        json!({"type": wire::EXTENSION_UI_RESPONSE, "id": native, "cancelled": true})
                    })
                    .collect();
                v.push(self.simple(wire::CLEAR_QUEUE));
                v.push(self.simple(wire::ABORT));
                v
            }
            HarnessCommand::Dequeue => vec![self.simple(wire::CLEAR_QUEUE)],
            HarnessCommand::Compact { instructions } => {
                let mut v = self.simple(wire::COMPACT);
                if let Some(i) = instructions {
                    v["customInstructions"] = json!(i);
                }
                vec![v]
            }
            HarnessCommand::SetSessionName { name } => {
                let mut v = self.simple(wire::SET_SESSION_NAME);
                v["name"] = json!(name);
                vec![v]
            }
            HarnessCommand::ExportHtml { output_path } => {
                let mut v = self.simple(wire::EXPORT_HTML);
                if let Some(path) = output_path {
                    v["outputPath"] = json!(path);
                }
                vec![v]
            }
            HarnessCommand::LastAssistantText => {
                vec![self.simple(wire::GET_LAST_ASSISTANT_TEXT)]
            }
            HarnessCommand::GetModels => {
                vec![self.simple(wire::GET_AVAILABLE_MODELS)]
            }
            HarnessCommand::GetThinkingLevels => {
                vec![self.simple(wire::GET_AVAILABLE_THINKING_LEVELS)]
            }
            HarnessCommand::SetModel { provider, model } => {
                let mut v = self.simple(wire::SET_MODEL);
                v["provider"] = json!(provider);
                v["modelId"] = json!(model);
                vec![v]
            }
            HarnessCommand::SetThinking(level) => {
                let mut v = self.simple(wire::SET_THINKING_LEVEL);
                v["level"] = json!(level);
                vec![v]
            }
            HarnessCommand::Respond {
                native_id,
                response,
            } => vec![self.respond(native_id, response)?],
            HarnessCommand::GetState => {
                vec![self.simple(wire::GET_STATE)]
            }
            HarnessCommand::GetStats => {
                vec![self.simple(wire::GET_SESSION_STATS)]
            }
            HarnessCommand::GetCommands => {
                vec![self.simple(wire::GET_COMMANDS)]
            }
            HarnessCommand::Hydrate { since } => {
                let mut v = self.simple(wire::GET_ENTRIES);
                if let Some(since) = since {
                    v["since"] = json!(since);
                }
                vec![v]
            }
        };
        // Only string ids on non-extension-UI responses are correlated.
        let response_ids = values
            .iter()
            .filter(|v| v["type"] != wire::EXTENSION_UI_RESPONSE)
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        Ok(crate::driver::EncodedCommand {
            lines: values.iter().map(Value::to_string).collect(),
            response_ids,
        })
    }

    fn prompt(&mut self, text: &str, mode: SendMode, origin: Origin, mut meta: DemiMeta) -> Value {
        let behavior = match mode {
            SendMode::Auto | SendMode::Steer => "steer",
            SendMode::FollowUp => "followUp",
        };
        // `_meta` is a shim-log annotation, NOT a supported Pi passthrough.
        let mut v = self.simple(wire::PROMPT);
        v["message"] = json!(text);
        v["streamingBehavior"] = json!(behavior);
        meta.origin = Some(origin);
        v["_meta"] = json!({"demi": meta});
        v
    }

    fn simple(&mut self, kind: &str) -> Value {
        let id = self.next_id();
        json!({"id": id, "type": kind})
    }

    fn respond(&self, native: &str, response: &InteractionResponse) -> Result<Value, EncodeError> {
        let dialog = self
            .dialogs
            .get(native)
            .ok_or_else(|| EncodeError::UnknownRequest(native.to_owned()))?;
        let InteractionResponse::Elicitation(resp) = response else {
            return Err(EncodeError::BadResponse(
                "Pi dialogs take form answers".into(),
            ));
        };
        let (key, val) = match &resp.action {
            ElicitationAction::Accept(accept) => {
                let answer = accept.content.as_ref().and_then(|c| c.get(ANSWER));
                let bad = |what: &str| EncodeError::BadResponse(format!("{what} for {native}"));
                let answer = answer.ok_or_else(|| bad("missing answer"))?;
                let answer = serde_json::to_value(answer)
                    .map_err(|e| EncodeError::BadResponse(e.to_string()))?;
                match dialog.method {
                    Method::Confirm => {
                        let b = answer.as_bool().ok_or_else(|| bad("expected a boolean"))?;
                        ("confirmed", json!(b))
                    }
                    Method::Select => {
                        let v = answer
                            .as_str()
                            .filter(|v| dialog.options.iter().any(|o| o == v));
                        (
                            "value",
                            json!(v.ok_or_else(|| bad("expected one of the options"))?),
                        )
                    }
                    Method::Input | Method::Editor => {
                        let v = answer.as_str().ok_or_else(|| bad("expected text"))?;
                        ("value", json!(v))
                    }
                }
            }
            _ => ("cancelled", json!(true)),
        };
        let reply = json!({"type": wire::EXTENSION_UI_RESPONSE, "id": native, key: val});
        Ok(reply)
    }
}

fn events_only(out: Vec<Decoded>) -> Vec<AgentEvent> {
    out.into_iter()
        .filter_map(|d| match d {
            Decoded::Event(e) => Some(e),
            _ => None,
        })
        .collect()
}

/// ACP diffs from Pi file-editing arguments.
fn edit_diffs(tool: &str, args: &Value, cwd: &Path) -> Vec<ToolCallContent> {
    let Some(path) = args["path"].as_str() else {
        return Vec::new();
    };
    // ACP diff paths are absolute.
    let path = cwd.join(path);
    match classify_pi(tool) {
        Some(Class::Edit) => args["edits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let new = e["newText"].as_str()?;
                let old = e["oldText"].as_str().map(str::to_owned);
                Some(ToolCallContent::Diff(Diff::new(&path, new).old_text(old)))
            })
            .collect(),
        Some(Class::Write) => args["content"]
            .as_str()
            .map(|c| vec![ToolCallContent::Diff(Diff::new(&path, c))])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}
