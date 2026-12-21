//! Additional proof for a direct lead's report, independent of normal
//! settlement and project/topic reply attribution. Pi 1.10 can append one
//! bridge-authored boundary reminder and start a context-only continuation
//! inside the same outer run. The continuation's manifest does not repeat the
//! opening, the first reply, or the reminder.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use demi_protocol::agent::ReportOutcome;
use demi_protocol::authority::ProjectAuthority;
use demi_protocol::delivery::TurnStatus;
use demi_protocol::ids::AgentId;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::project_reply::{assistant_text, fingerprint, report_tool_turns};
use super::project_result::{ProjectOpening, read_only};
use super::{Decoded, Dialog, Method, text_of, wire};
use crate::driver::ReportWitness;

const STATUS_KEY: &str = "demi.project_report.v1";
const CORRECTION_KEY: &str = "demi-project-report-correction";
const CORRECTION_TEXT: &str = "Restate your final answer now, without doing more work. Begin with exactly one first line: Outcome: complete, Outcome: chat, or Outcome: blocked. Use complete for a finished work report, chat for an ordinary reply, or blocked when work cannot finish. Follow that line with a nonempty answer. Do not claim unfinished work is complete.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    epoch: String,
    attempt: u32,
    authority: ProjectAuthority,
    digest: String,
}

/// A fresh Send or delivery can use extra report evidence. Once used, it
/// can never establish reply attribution or change the raw fallback result.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReportPath {
    Strict,
    Eligible,
    ReportOnly,
    Compacted,
}

impl ReportPath {
    // An out-of-place private marker must not be mistaken for ordinary
    // status traffic. Drop a candidate already using the report exception,
    // or disallow that exception without changing the strict paths.
    pub(super) fn reject_exception(&mut self) -> bool {
        std::mem::replace(self, Self::Strict).report_only()
    }

    pub(super) fn report_only(self) -> bool {
        matches!(self, Self::ReportOnly | Self::Compacted)
    }

    pub(super) fn accept_metadata(&mut self, r: &Value) -> bool {
        if *self == Self::Strict || !report_metadata(r) {
            return false;
        }
        if *self == Self::Eligible {
            *self = Self::ReportOnly;
        }
        true
    }

    // Pi 1.10 emits no pair ID. The caller must be at a supported boundary,
    // then require the matching end before advancing the prompt or turn.
    pub(super) fn start_threshold(&mut self, r: &Value) -> bool {
        if *self == Self::Strict || r["reason"] != "threshold" || !exact_fields(r, 2, &[]) {
            return false;
        }
        *self = Self::Compacted;
        true
    }
}

pub(super) fn threshold_succeeded(r: &Value) -> bool {
    let result = &r["result"];
    r["reason"] == "threshold"
        && r["aborted"] == false
        && r["willRetry"] == false
        && exact_fields(r, 5, &[])
        && exact_fields(result, 4, &["usage", "details"])
        && ["summary", "firstKeptEntryId"]
            .iter()
            .all(|k| result[k].as_str().is_some_and(|s| !s.trim().is_empty()))
        && result["tokensBefore"].is_u64()
        && result["estimatedTokensAfter"].is_u64()
        && result.get("usage").is_none_or(Value::is_object)
        && result.get("details").is_none_or(Value::is_object)
}

// Pi 1.10 session-format: CustomEntry persists opaque extension state;
// CustomMessageEntry, even with display:false, adds model context instead.
// Fire-and-forget RPC UI updates neither submit input nor need a reply.
// Private bridge markers are handled before either verifier, never here.
fn report_metadata(r: &Value) -> bool {
    let nonempty = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
    let extension_key = |v: &Value| {
        v.as_str().is_some_and(|s| {
            let key = s.trim();
            !key.is_empty()
                && !key
                    .get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("demi"))
        })
    };
    match r["type"].as_str() {
        Some("session_info_changed") => {
            exact_fields(r, 1, &["name"]) && r.get("name").is_none_or(Value::is_string)
        }
        Some("entry_appended") => {
            let entry = &r["entry"];
            exact_fields(r, 2, &[])
                && nonempty(&entry["id"])
                && nonempty(&entry["timestamp"])
                && entry
                    .get("parentId")
                    .is_some_and(|v| v.is_null() || nonempty(v))
                && match entry["type"].as_str() {
                    Some("custom") => {
                        extension_key(&entry["customType"]) && exact_fields(entry, 5, &["data"])
                    }
                    Some("usage") => {
                        exact_fields(entry, 8, &["note"])
                            && ["kind", "provider", "model"]
                                .iter()
                                .all(|key| entry[key].is_string())
                            && entry["usage"].is_object()
                            && entry.get("note").is_none_or(Value::is_string)
                    }
                    _ => false,
                }
        }
        Some("extension_ui_request") if nonempty(&r["id"]) => match r["method"].as_str() {
            Some("setStatus") => {
                exact_fields(r, 4, &["statusText"])
                    && extension_key(&r["statusKey"])
                    && r.get("statusText").is_none_or(Value::is_string)
            }
            Some("setWidget") => {
                exact_fields(r, 4, &["widgetLines", "widgetPlacement"])
                    && extension_key(&r["widgetKey"])
                    && r.get("widgetLines").is_none_or(|v| {
                        v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
                    })
                    && r.get("widgetPlacement")
                        .is_none_or(|v| matches!(v.as_str(), Some("aboveEditor" | "belowEditor")))
            }
            Some("notify") => {
                exact_fields(r, 4, &["notifyType"])
                    && r["message"].is_string()
                    && r.get("notifyType")
                        .is_none_or(|v| matches!(v.as_str(), Some("info" | "warning" | "error")))
            }
            Some("setTitle") => exact_fields(r, 4, &[]) && r["title"].is_string(),
            Some("set_editor_text") => exact_fields(r, 4, &[]) && r["text"].is_string(),
            _ => false,
        },
        _ => false,
    }
}

// Callers verify each required field. Unknown or mixed records stay opaque.
fn exact_fields(value: &Value, required: usize, optional: &[&str]) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.len()
            == required
                + optional
                    .iter()
                    .filter(|&&key| obj.contains_key(key))
                    .count()
    })
}

pub(super) struct ProjectReport {
    path: ReportPath,
    // Each WaitSources proof consumes exactly one earlier private marker,
    // with the same tool id and result digest. An unmatched marker must not
    // become ordinary footer traffic on the new report-only path.
    pub(super) unverified_waits: usize,
    segment: Segment,
    phase: Phase,
    // Keep resolved ids until outer settlement so they can't be reused by a
    // later or corrected tool turn. Dialogs do not appear in agent_end.
    dialogs: HashMap<String, DialogState>,
    // Clear/abort can't add context. Keep their exact receipts transparent to
    // a raw fallback, but their presence permanently forbids report promotion.
    stop_commands: Vec<(String, &'static str)>,
    opening_id: String,
    steers: HashMap<String, Steer>,
    // Steers and compaction require the exact wire order, including the
    // placement of any additional users among tool turns.
    intermediate: Vec<[u8; 32]>,
    edges_intact: bool,
}

enum Steer {
    Pending(String),
    Queued(String),
    Consumed,
}

enum DialogState {
    Open,
    Resolved,
}

enum Segment {
    Opening { user: [u8; 32], system: Option<u64> },
    Corrected(Option<OriginalReply>),
}

struct OriginalReply {
    id: String,
    text: String,
}

enum Phase {
    Open,
    Stream { timestamp: u64, text: Sha256 },
    ToolTurn(usize),
    BetweenToolTurns,
    Compacting,
    Compacted,
    AwaitSteer,
    SteerStream([u8; 32]),
    Final(TerminalReply),
    TurnEnded(TerminalReply),
    Ended(TerminalReply),
    CorrectionAppended,
    CorrectionStarted,
    Marked(TerminalReply, ProjectAuthority),
    Settling(TerminalReply, Option<ProjectAuthority>),
}

struct TerminalReply {
    id: String,
    timestamp: u64,
    stop: &'static str,
    blocks: [u8; 32],
    whole: [u8; 32],
    digest: String,
    missing: bool,
}

impl TerminalReply {
    fn matches(&self, message: &Value) -> bool {
        message["timestamp"].as_u64() == Some(self.timestamp)
            && message["stopReason"] == self.stop
            && assistant_text(message).is_some_and(|text| text.blocks == self.blocks)
    }
}

impl ProjectReport {
    pub(super) fn from_opening(opening: &ProjectOpening, message: &Value) -> Option<Self> {
        // Director-facing topic and control notices aren't lead work. A
        // witnessed child result can start an eligible integration run.
        if opening.topic.is_some() || opening.notice.is_some() {
            return None;
        }
        Some(Self {
            path: opening.report_path,
            unverified_waits: 0,
            segment: Segment::Opening {
                user: fingerprint(message),
                system: opening.system,
            },
            phase: Phase::Open,
            dialogs: HashMap::new(),
            stop_commands: Vec::new(),
            opening_id: opening.prompt_id.clone(),
            steers: HashMap::new(),
            intermediate: Vec::new(),
            edges_intact: true,
        })
    }

    /// Consume the private status even if there is no valid candidate. A
    /// duplicate, malformed, stale, or premature marker drops this candidate.
    pub(super) fn marker(
        slot: &mut Option<Self>,
        r: &Value,
        agent: &AgentId,
        run: Option<(&str, u32)>,
    ) -> bool {
        if r["type"] != "extension_ui_request"
            || r["method"] != "setStatus"
            || r["statusKey"] != STATUS_KEY
        {
            return false;
        }
        if let Some(mut report) = slot.take()
            && report.stop_commands.is_empty()
            && let Phase::Ended(reply) = report.phase
            && reply.stop == "stop"
            && let Some((epoch, attempt)) = run
            && let Some(marker) = r["statusText"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Marker>(text).ok())
            && marker.epoch == epoch
            && marker.attempt == attempt
            && &marker.authority.lead_id == agent
            && &marker.authority.director_id != agent
            && !marker.authority.director_id.0.is_empty()
            && marker.digest == reply.digest
        {
            report.phase = Phase::Marked(reply, marker.authority);
            *slot = Some(report);
        }
        true
    }

    pub(super) fn origin_marker(slot: &mut Option<Self>, settling: bool) {
        if let Some(mut report) = slot.take()
            && settling
        {
            report.phase = match report.phase {
                Phase::Marked(reply, authority) => Phase::Settling(reply, Some(authority)),
                Phase::Ended(reply) if reply.stop != "stop" => Phase::Settling(reply, None),
                _ => return,
            };
            *slot = Some(report);
        }
    }

    pub(super) fn input(slot: &mut Option<Self>, r: &Value, dialog: Option<&Dialog>) {
        *slot = slot.take().and_then(|mut report| {
            if matches!(report.segment, Segment::Opening { .. })
                && matches!(
                    report.phase,
                    Phase::Open
                        | Phase::BetweenToolTurns
                        | Phase::Stream { .. }
                        | Phase::ToolTurn(_)
                )
                && let Some(ReportPrompt::Steerable(id, text)) = report_prompt(r)
                && id != report.opening_id
                && let Entry::Vacant(entry) = report.steers.entry(id.to_owned())
            {
                entry.insert(Steer::Pending(text.to_owned()));
                return Some(report);
            }
            if matches!(report.segment, Segment::Corrected(Some(_)))
                && let Some(command) = stop_command(r)
                && let Some(id) = r["id"].as_str().filter(|id| !id.is_empty())
                && !report
                    .stop_commands
                    .iter()
                    .any(|(seen, kind)| seen == id || *kind == command)
            {
                report.stop_commands.push((id.to_owned(), command));
                return Some(report);
            }
            // A typed response closes only an observed, still-live dialog.
            // It isn't a competing prompt and Pi doesn't send a receipt.
            if !matches!(report.phase, Phase::ToolTurn(_))
                || r["type"] != wire::EXTENSION_UI_RESPONSE
                || !valid_dialog_response(r, dialog?)
            {
                return None;
            }
            let entry = report.dialogs.get_mut(r["id"].as_str()?)?;
            if !matches!(entry, DialogState::Open) {
                return None;
            }
            *entry = DialogState::Resolved;
            Some(report)
        });
    }

    pub(super) fn observe(
        slot: &mut Option<Self>,
        r: &Value,
        message_id: Option<&str>,
        final_text: &str,
    ) {
        *slot = slot
            .take()
            .and_then(|report| report.next(r, message_id, final_text));
    }

    /// Inspect consumption emitted by PendingPrompts for this message_end
    /// only. Do not try to identify a queue row from its text here.
    pub(super) fn user_end(slot: &mut Option<Self>, msg: &Value, decoded: &[Decoded]) {
        *slot = slot.take().and_then(|mut report| {
            let Phase::SteerStream(start) = report.phase else {
                return None;
            };
            let mut consumed = decoded.iter().filter_map(|d| match d {
                Decoded::Consumed(id) => Some(id),
                _ => None,
            });
            let steer = report.steers.get_mut(consumed.next()?)?;
            let Steer::Queued(text) = steer else {
                return None;
            };
            let end = fingerprint(msg);
            if consumed.next().is_some() || start != end || plain_user(msg) != Some(text) {
                return None;
            }
            *steer = Steer::Consumed;
            report.intermediate.push(end);
            report.phase = Phase::Open;
            Some(report)
        });
    }

    fn next(mut self, r: &Value, message_id: Option<&str>, final_text: &str) -> Option<Self> {
        let msg = &r["message"];
        // These checks constrain the extra traffic to the tracked steers;
        // the queue decoder still provides the unique consumption receipt.
        let queue_in_scope = r["type"] == "queue_update" && self.queue_in_scope(r);
        self.phase = match (self.phase, r["type"].as_str()?) {
            (phase, "response") if read_only(&r["command"]) => phase,
            (phase, "response")
                if matches!(
                    phase,
                    Phase::Open
                        | Phase::BetweenToolTurns
                        | Phase::Stream { .. }
                        | Phase::ToolTurn(_)
                        | Phase::Final(_)
                        | Phase::TurnEnded(_)
                        | Phase::AwaitSteer
                ) && r["command"] == wire::PROMPT
                    && r["success"] == true
                    && r["data"]["disposition"] == "queued"
                    && r["data"].as_object().is_some_and(|data| data.len() == 1)
                    && r.as_object().is_some_and(|fields| fields.len() == 5) =>
            {
                let steer = self.steers.get_mut(r["id"].as_str()?)?;
                let Steer::Pending(text) = steer else {
                    return None;
                };
                *steer = Steer::Queued(std::mem::take(text));
                phase
            }
            (phase, "queue_update")
                if queue_in_scope
                    && matches!(
                        phase,
                        Phase::Open
                            | Phase::BetweenToolTurns
                            | Phase::Stream { .. }
                            | Phase::ToolTurn(_)
                            | Phase::Final(_)
                            | Phase::TurnEnded(_)
                            | Phase::AwaitSteer
                    ) =>
            {
                phase
            }
            (phase, "response")
                if self
                    .stop_commands
                    .iter()
                    .any(|(id, command)| r["id"] == id.as_str() && r["command"] == *command) =>
            {
                phase
            }
            (phase, "session_info_changed" | "thinking_level_changed") => phase,
            (phase, "entry_appended")
                if matches!(
                    r["entry"]["type"].as_str(),
                    Some("model_change" | "thinking_level_change" | "usage")
                ) =>
            {
                phase
            }
            (phase, _) if self.path.accept_metadata(r) => phase,
            (Phase::Open | Phase::AwaitSteer, "message_start") if msg["role"] == "user" => {
                let text = plain_user(msg)?;
                if !self
                    .steers
                    .values()
                    .any(|s| matches!(s, Steer::Queued(t) if t == text))
                {
                    return None;
                }
                Phase::SteerStream(fingerprint(msg))
            }
            (phase @ (Phase::Open | Phase::BetweenToolTurns), "message_start")
                if msg["role"] == "assistant" =>
            {
                self.edges_intact &= matches!(phase, Phase::Open);
                Phase::Stream {
                    timestamp: msg["timestamp"].as_u64()?,
                    text: Sha256::new(),
                }
            }
            (
                Phase::Stream {
                    timestamp,
                    mut text,
                },
                "message_update",
            ) => {
                if !msg.is_null() && msg["role"] != "assistant" {
                    self.edges_intact = false;
                    if !self.steers.is_empty() {
                        return None;
                    }
                }
                let event = &r["assistantMessageEvent"];
                if event["type"] == "text_delta" {
                    text.update(event["delta"].as_str()?.as_bytes());
                }
                Phase::Stream { timestamp, text }
            }
            (Phase::Stream { timestamp, text }, "message_end")
                if msg["role"] == "assistant" && msg["timestamp"].as_u64() == Some(timestamp) =>
            {
                if msg["stopReason"] == "toolUse" {
                    let start = self.intermediate.len();
                    self.intermediate.push(fingerprint(msg));
                    // With additional work in the corrected segment, don't
                    // substitute an earlier reply for its failed output.
                    if let Segment::Corrected(original) = &mut self.segment {
                        *original = None;
                    }
                    Phase::ToolTurn(start)
                } else {
                    let terminal = assistant_text(msg)?;
                    let observed: [u8; 32] = text.finalize().into();
                    if terminal.stream != observed {
                        return None;
                    }
                    let exact = text_of(&msg["content"]);
                    let can_fallback = exact.trim().is_empty()
                        && matches!(self.segment, Segment::Corrected(Some(_)));
                    let stop = match msg["stopReason"].as_str()? {
                        "stop" => "stop",
                        "error" if can_fallback => "error",
                        "aborted" if can_fallback => "aborted",
                        _ => return None,
                    };
                    Phase::Final(TerminalReply {
                        id: message_id?.to_owned(),
                        timestamp,
                        stop,
                        blocks: terminal.blocks,
                        whole: fingerprint(msg),
                        digest: digest(&exact),
                        missing: ReportOutcome::parse(&exact).0 == ReportOutcome::Missing,
                    })
                }
            }
            // prepareNextTurn can compact after a completed tool turn.
            // Never carry a terminal answer across a compaction: require
            // another turn_start, then a fresh streamed assistant.
            (Phase::BetweenToolTurns, "compaction_start")
                if matches!(self.segment, Segment::Opening { .. })
                    && self.path.start_threshold(r) =>
            {
                Phase::Compacting
            }
            (Phase::Compacting, "compaction_end") if threshold_succeeded(r) => Phase::Compacted,
            (Phase::BetweenToolTurns | Phase::Compacted, "turn_start") => Phase::Open,
            (Phase::Open, "turn_start") => {
                self.edges_intact = false;
                Phase::Open
            }
            (phase @ Phase::ToolTurn(_), "message_start") if msg["role"] == "toolResult" => phase,
            (phase @ Phase::ToolTurn(_), "message_end") if msg["role"] == "toolResult" => {
                self.intermediate.push(fingerprint(msg));
                phase
            }
            (
                phase @ Phase::ToolTurn(_),
                "tool_execution_start" | "tool_execution_update" | "tool_execution_end",
            ) => phase,
            (phase @ Phase::ToolTurn(_), "extension_ui_request") => {
                let Entry::Vacant(entry) = self.dialogs.entry(native_dialog_id(r)?.to_owned())
                else {
                    return None;
                };
                entry.insert(DialogState::Open);
                phase
            }
            (Phase::ToolTurn(start), "turn_end")
                if self
                    .dialogs
                    .values()
                    .all(|d| matches!(d, DialogState::Resolved)) =>
            {
                // Both a steering poll and threshold compaction need this
                // exact edge, even if neither has been observed yet.
                let (assistant, results) = self.intermediate[start..].split_first()?;
                self.edges_intact &= *assistant == fingerprint(msg)
                    && r["toolResults"].as_array().is_some_and(|list| {
                        list.iter().map(fingerprint).eq(results.iter().copied())
                    });
                Phase::BetweenToolTurns
            }
            (Phase::Final(reply), "turn_end")
                if reply.matches(msg) && r["toolResults"].as_array().is_some_and(Vec::is_empty) =>
            {
                self.edges_intact &= reply.whole == fingerprint(msg);
                Phase::TurnEnded(reply)
            }
            (Phase::TurnEnded(reply), "turn_start")
                if reply.stop == "stop"
                    && self.steers.values().any(|s| !matches!(s, Steer::Consumed)) =>
            {
                // Pi can finish an assistant without tools before polling
                // the queue. That answer is not final if a new turn consumes
                // the steer; require that user before streaming any reply.
                self.intermediate.push(reply.whole);
                Phase::AwaitSteer
            }
            (Phase::TurnEnded(reply), "agent_end") if r["willRetry"] == false => {
                let (assistant, previous) = r["messages"].as_array()?.split_last()?;
                let compacted = self.path == ReportPath::Compacted;
                let exact = compacted || !self.steers.is_empty();
                if !reply.matches(assistant)
                    || (compacted && reply.whole != fingerprint(assistant))
                    || (exact && !self.edges_intact)
                    || self.steers.values().any(|s| !matches!(s, Steer::Consumed))
                    || !self
                        .segment
                        .verify(previous, exact.then_some(&self.intermediate))
                {
                    return None;
                }
                Phase::Ended(reply)
            }
            (Phase::Ended(reply), "entry_appended")
                if self.steers.is_empty()
                    && matches!(self.segment, Segment::Opening { .. })
                    && reply.stop == "stop"
                    && reply.missing
                    && correction(&r["entry"]) =>
            {
                // Drop the previous terminal candidate before accepting a
                // second low-level start, and never open this edge twice.
                self.intermediate.clear();
                self.segment =
                    Segment::Corrected((!final_text.trim().is_empty()).then(|| OriginalReply {
                        id: reply.id,
                        text: final_text.to_owned(),
                    }));
                Phase::CorrectionAppended
            }
            (Phase::CorrectionAppended, "agent_start") => Phase::CorrectionStarted,
            (Phase::CorrectionStarted, "turn_start") => Phase::Open,
            // New or injected input, retries, compaction, unexpected run
            // edges and context changes must not promote an earlier answer.
            _ => return None,
        };
        Some(self)
    }

    fn queue_in_scope(&self, r: &Value) -> bool {
        let active = self.steers.values().filter_map(|s| match s {
            Steer::Pending(text) | Steer::Queued(text) => Some(text),
            Steer::Consumed => None,
        });
        let count = active.clone().count();
        count > 0
            && r["followUp"].as_array().is_some_and(Vec::is_empty)
            && r["steering"].as_array().is_some_and(|rows| {
                rows.len() <= count
                    && rows.iter().all(|row| {
                        row.as_str()
                            .is_some_and(|text| active.clone().any(|candidate| candidate == text))
                    })
            })
    }

    pub(super) fn settle(
        slot: &mut Option<Self>,
        status: Option<&TurnStatus>,
        message_id: &mut Option<String>,
        text: &mut String,
    ) -> Option<ReportWitness> {
        let report = slot.take()?;
        let Phase::Settling(reply, authority) = report.phase else {
            return None;
        };
        if message_id.as_ref() != Some(&reply.id)
            || digest(text) != reply.digest
            || (report.path.report_only() && report.unverified_waits != 0)
        {
            return None;
        }
        match (status?, authority, reply.stop) {
            (TurnStatus::Done, Some(authority), "stop") if report.stop_commands.is_empty() => {
                Some(ReportWitness {
                    authority,
                    outcome: ReportOutcome::parse(text).0,
                })
            }
            (TurnStatus::Aborted, None, "aborted")
            | (TurnStatus::Error | TurnStatus::RateLimited, None, "error") => {
                if !report.path.report_only()
                    && let Segment::Corrected(Some(original)) = report.segment
                {
                    *message_id = Some(original.id);
                    *text = original.text;
                }
                None
            }
            _ => None,
        }
    }
}

impl Segment {
    fn verify(&self, mut previous: &[Value], streamed: Option<&[[u8; 32]]>) -> bool {
        if let Self::Opening { user, system } = self {
            if let Some(time) = system {
                let Some((first, rest)) = previous.split_first() else {
                    return false;
                };
                if first["role"] != "system" || first["timestamp"].as_u64() != Some(*time) {
                    return false;
                }
                previous = rest;
            }
            let Some((first, rest)) = previous.split_first() else {
                return false;
            };
            if fingerprint(first) != *user {
                return false;
            }
            previous = rest;
        }
        if let Some(streamed) = streamed {
            if !previous
                .iter()
                .map(fingerprint)
                .eq(streamed.iter().copied())
            {
                return false;
            }
            // Each boundary follows complete tool turns, possibly ending
            // in the witnessed provisional stop before a steering poll.
            let mut segments = previous.split(|m| m["role"] == "user").peekable();
            while let Some(segment) = segments.next() {
                let tools = match segment.split_last() {
                    Some((last, prefix))
                        if segments.peek().is_some()
                            && last["role"] == "assistant"
                            && last["stopReason"] == "stop" =>
                    {
                        prefix
                    }
                    _ => segment,
                };
                if !report_tool_turns(tools) {
                    return false;
                }
            }
            return true;
        }
        report_tool_turns(previous)
    }
}

// The same journal shape can mean either a new prompt or a busy steer.
// Explicit Resume uses bare Demi + steer, while deliveries use followUp.
// Both require a fresh started opening, never a queued steer receipt.
pub(super) enum ReportPrompt<'a> {
    // An owner attachment SendIdle cannot be queued or establish reply attribution.
    Attachment,
    OpeningOnly,
    Steerable(&'a str, &'a str),
}

pub(super) fn report_prompt(r: &Value) -> Option<ReportPrompt<'_>> {
    let id = r["id"].as_str().filter(|id| !id.is_empty())?;
    let text = r["message"].as_str()?;
    let slash = text.split_whitespace().next()?.strip_prefix('/');
    if r["type"] != wire::PROMPT
        || !exact_fields(&r["_meta"], 1, &[])
        || slash.is_some_and(|name| !demi_protocol::project::project_path_token(name))
    {
        return None;
    }
    let meta = &r["_meta"]["demi"];
    if r.get("streamingBehavior").is_none() {
        // Recognize only the native SendIdle journal shape. Never infer an
        // attachment from path-like prompt text or a missing mode alone.
        let excerpt = meta["attachmentPromptExcerpt"].as_str()?;
        return (exact_fields(r, 4, &[])
            && exact_fields(meta, 2, &[])
            && meta["origin"] == "human"
            && !excerpt.is_empty()
            && demi_protocol::delivery::owner_prompt_excerpt(excerpt) == excerpt
            && !text.trim_start().starts_with(['/', '!']))
        .then_some(ReportPrompt::Attachment);
    }
    if !exact_fields(r, 5, &[]) {
        return None;
    }
    let bare = exact_fields(meta, 1, &[]);
    match (meta["origin"].as_str()?, r["streamingBehavior"].as_str()?) {
        ("human" | "director" | "agent", "steer") if bare && slash.is_none() => {
            Some(ReportPrompt::Steerable(id, text))
        }
        ("human" | "director" | "agent" | "demi", "steer" | "followUp") if bare => {
            Some(ReportPrompt::OpeningOnly)
        }
        // ProjectPrompt checks the actual project edge before admission.
        ("demi", "followUp") if exact_fields(meta, 2, &[]) => {
            let project = &meta["projectResult"];
            (exact_fields(project, 2, &[])
                && project["rootId"].is_string()
                && project["leadId"].as_str().is_some_and(|id| !id.is_empty()))
            .then_some(ReportPrompt::OpeningOnly)
        }
        _ => None,
    }
}

fn plain_user(msg: &Value) -> Option<&str> {
    let [block] = msg["content"].as_array()?.as_slice() else {
        return None;
    };
    msg["timestamp"].as_u64()?;
    (msg["role"] == "user"
        && block["type"] == "text"
        && msg.as_object().is_some_and(|fields| fields.len() == 3)
        && block.as_object().is_some_and(|fields| fields.len() == 2))
    .then_some(())?;
    block["text"].as_str()
}

fn stop_command(r: &Value) -> Option<&'static str> {
    match r["type"].as_str()? {
        wire::CLEAR_QUEUE => Some(wire::CLEAR_QUEUE),
        wire::ABORT => Some(wire::ABORT),
        _ => None,
    }
}

/// Narrower than transcript decoding: an unknown or malformed UI record
/// still reaches the display, but is not report evidence.
fn native_dialog_id(r: &Value) -> Option<&str> {
    let id = r["id"].as_str().filter(|id| !id.is_empty())?;
    r["title"].as_str()?;
    if !r.get("timeout").is_none_or(|v| v.as_u64().is_some()) {
        return None;
    }
    match r["method"].as_str()? {
        "select"
            if r["options"].as_array().is_some_and(|options| {
                !options.is_empty() && options.iter().all(Value::is_string)
            }) =>
        {
            Some(id)
        }
        "confirm" if r["message"].is_string() => Some(id),
        "input" if r.get("placeholder").is_none_or(Value::is_string) => Some(id),
        "editor" if r.get("prefill").is_none_or(Value::is_string) => Some(id),
        _ => None,
    }
}

fn valid_dialog_response(r: &Value, dialog: &Dialog) -> bool {
    // Pi's one-of reply fields are not interchangeable. Reject a record with
    // multiple fields even if Pi happens to accept one of them.
    if !r.as_object().is_some_and(|obj| obj.len() == 3) {
        return false;
    }
    r["cancelled"] == true
        || match dialog.method {
            Method::Confirm => r["confirmed"].is_boolean(),
            Method::Select => r["value"]
                .as_str()
                .is_some_and(|value| dialog.options.iter().any(|option| option == value)),
            Method::Input | Method::Editor => r["value"].is_string(),
        }
}

fn correction(entry: &Value) -> bool {
    entry["type"] == "custom_message"
        && entry["customType"] == CORRECTION_KEY
        && entry["display"] == false
        && entry["content"] == CORRECTION_TEXT
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
