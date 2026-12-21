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
use super::{Dialog, Method, text_of, wire};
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

pub(super) struct ProjectReport {
    segment: Segment,
    phase: Phase,
    // Keep resolved ids until outer settlement so they can't be reused by a
    // later or corrected tool turn. Dialogs do not appear in agent_end.
    dialogs: HashMap<String, DialogState>,
    // Clear/abort can't add context. Keep their exact receipts transparent to
    // a raw fallback, but their presence permanently forbids report promotion.
    stop_commands: Vec<(String, &'static str)>,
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
    ToolTurn,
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
            segment: Segment::Opening {
                user: fingerprint(message),
                system: opening.system,
            },
            phase: Phase::Open,
            dialogs: HashMap::new(),
            stop_commands: Vec::new(),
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

    /// A typed response closes only an observed, still-live dialog from this
    /// tool turn. It isn't a competing prompt and Pi doesn't send a receipt.
    pub(super) fn input(slot: &mut Option<Self>, r: &Value, dialog: Option<&Dialog>) {
        *slot = slot.take().and_then(|mut report| {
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
            if !matches!(report.phase, Phase::ToolTurn)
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

    fn next(mut self, r: &Value, message_id: Option<&str>, final_text: &str) -> Option<Self> {
        let msg = &r["message"];
        self.phase = match (self.phase, r["type"].as_str()?) {
            (phase, "response") if read_only(&r["command"]) => phase,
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
            (Phase::Open, "message_start") if msg["role"] == "assistant" => Phase::Stream {
                timestamp: msg["timestamp"].as_u64()?,
                text: Sha256::new(),
            },
            (
                Phase::Stream {
                    timestamp,
                    mut text,
                },
                "message_update",
            ) => {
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
                    // With additional work in the corrected segment, don't
                    // substitute an earlier reply for its failed output.
                    if let Segment::Corrected(original) = &mut self.segment {
                        *original = None;
                    }
                    Phase::ToolTurn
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
                        digest: digest(&exact),
                        missing: ReportOutcome::parse(&exact).0 == ReportOutcome::Missing,
                    })
                }
            }
            (Phase::Open, "turn_start") => Phase::Open,
            (Phase::ToolTurn, "message_start" | "message_end") if msg["role"] == "toolResult" => {
                Phase::ToolTurn
            }
            (
                Phase::ToolTurn,
                "tool_execution_start" | "tool_execution_update" | "tool_execution_end",
            ) => Phase::ToolTurn,
            (Phase::ToolTurn, "extension_ui_request") => {
                let Entry::Vacant(entry) = self.dialogs.entry(native_dialog_id(r)?.to_owned())
                else {
                    return None;
                };
                entry.insert(DialogState::Open);
                Phase::ToolTurn
            }
            (Phase::ToolTurn, "turn_end")
                if self
                    .dialogs
                    .values()
                    .all(|d| matches!(d, DialogState::Resolved)) =>
            {
                Phase::Open
            }
            (Phase::Final(reply), "turn_end")
                if reply.matches(msg) && r["toolResults"].as_array().is_some_and(Vec::is_empty) =>
            {
                Phase::TurnEnded(reply)
            }
            (Phase::TurnEnded(reply), "agent_end") if r["willRetry"] == false => {
                let (assistant, previous) = r["messages"].as_array()?.split_last()?;
                if !reply.matches(assistant) || !self.segment.verify(previous) {
                    return None;
                }
                Phase::Ended(reply)
            }
            (Phase::Ended(reply), "entry_appended")
                if matches!(self.segment, Segment::Opening { .. })
                    && reply.stop == "stop"
                    && reply.missing
                    && correction(&r["entry"]) =>
            {
                // Drop the previous terminal candidate before accepting a
                // second low-level start, and never open this edge twice.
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
        if message_id.as_ref() != Some(&reply.id) || digest(text) != reply.digest {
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
                if let Segment::Corrected(Some(original)) = report.segment {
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
    fn verify(&self, mut previous: &[Value]) -> bool {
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
        report_tool_turns(previous)
    }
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
