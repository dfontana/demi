//! Prove the *opening* user message of a correlated RPC-started run. Pi 1.7
//! ignores `_meta`; it is a local journal annotation, not a Pi message field.
//! Pi emits the RPC `started` receipt just before calling `agent.prompt`,
//! which can still fail if overlapping preflights raced for the agent loop.
//! The bridge witnesses *every* actual run preparation and its first loop
//! start. An unbroken startup epoch with exactly one outstanding preparation
//! ties that receipt to that loop. Its opening user message must be intact.
//! Queued sends, overlap and unrecognized sequences stay raw.

use demi_protocol::ids::AgentId;
use demi_protocol::meta::{
    CoordinationNotice, DemiMeta, Origin, ProjectResultProvenance, TopicLinkV2,
};
use serde::Deserialize;
use serde_json::Value;

use super::project_reply::ProjectReply;
use super::project_report::{ReportPath, ReportPrompt, report_prompt, threshold_succeeded};
use super::wire;

const STATUS_KEY: &str = "demi.project_origin.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    kind: MarkerKind,
    epoch: String,
    attempt: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MarkerKind {
    Ready,
    Prepared,
    Running,
    Settled,
    Fenced,
}

#[derive(Default)]
pub(super) struct ProjectWitness {
    state: WitnessState,
}

#[derive(Default)]
enum WitnessState {
    #[default]
    New,
    Active {
        epoch: String,
        attempt: u32,
        phase: WitnessPhase,
    },
    Disabled,
}

#[derive(Clone, Copy)]
enum WitnessPhase {
    Idle,
    Prepared,
    Starting,
    Running,
    Settling,
}

impl ProjectWitness {
    pub(super) fn running(&self) -> bool {
        self.running_identity().is_some()
    }

    pub(super) fn running_identity(&self) -> Option<(&str, u32)> {
        match &self.state {
            WitnessState::Active {
                epoch,
                attempt,
                phase: WitnessPhase::Running,
            } => Some((epoch, *attempt)),
            _ => None,
        }
    }

    pub(super) fn settling(&self) -> bool {
        matches!(
            self.state,
            WitnessState::Active {
                phase: WitnessPhase::Settling,
                ..
            }
        )
    }

    pub(super) fn disable(&mut self) {
        self.state = WitnessState::Disabled;
    }

    /// Consume the private journal markers without exposing them to clients.
    pub(super) fn marker(
        &mut self,
        r: &Value,
        prompt: &mut Option<ProjectPrompt>,
        reply: &mut Option<ProjectReply>,
    ) -> bool {
        if r["type"] != "extension_ui_request"
            || r["method"] != "setStatus"
            || r["statusKey"] != STATUS_KEY
        {
            return false;
        }
        let parsed = r["statusText"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Marker>(text).ok());
        if let Some(marker) = parsed
            && self.apply_marker(&marker)
        {
            ProjectReply::marker(reply, matches!(marker.kind, MarkerKind::Settled));
            ProjectPrompt::marker(prompt, marker);
            return true;
        }
        self.disable();
        *prompt = None;
        *reply = None;
        true
    }

    fn apply_marker(&mut self, marker: &Marker) -> bool {
        match (&mut self.state, &marker.kind) {
            (WitnessState::New, MarkerKind::Ready)
                if marker.attempt == 0 && !marker.epoch.is_empty() && marker.epoch.len() <= 64 =>
            {
                self.state = WitnessState::Active {
                    epoch: marker.epoch.clone(),
                    attempt: 0,
                    phase: WitnessPhase::Idle,
                };
                true
            }
            (
                WitnessState::Active {
                    epoch,
                    attempt,
                    phase,
                },
                kind,
            ) if epoch == &marker.epoch => {
                *phase = match (*phase, kind) {
                    (WitnessPhase::Idle, MarkerKind::Prepared)
                        if attempt.checked_add(1) == Some(marker.attempt) =>
                    {
                        *attempt = marker.attempt;
                        WitnessPhase::Prepared
                    }
                    (WitnessPhase::Prepared, MarkerKind::Running) if *attempt == marker.attempt => {
                        WitnessPhase::Starting
                    }
                    (WitnessPhase::Running, MarkerKind::Settled) if *attempt == marker.attempt => {
                        WitnessPhase::Settling
                    }
                    _ => return false,
                };
                true
            }
            _ => false,
        }
    }

    /// The bridge's settle hook runs *before* the public native record. Do not
    /// allow another candidate in that gap, or trust missing/reordered edges.
    pub(super) fn native_edge(
        &mut self,
        r: &Value,
        prompt: &mut Option<ProjectPrompt>,
        reply: &mut Option<ProjectReply>,
    ) {
        match (r["type"].as_str(), &mut self.state) {
            (
                Some("agent_start"),
                WitnessState::Active {
                    phase: phase @ WitnessPhase::Starting,
                    ..
                },
            ) => {
                *phase = WitnessPhase::Running;
            }
            (
                Some("agent_start"),
                WitnessState::Active {
                    phase: WitnessPhase::Running,
                    ..
                },
            ) => {}
            (
                Some("agent_settled"),
                WitnessState::Active {
                    phase: phase @ WitnessPhase::Settling,
                    ..
                },
            ) => {
                *phase = WitnessPhase::Idle;
            }
            (Some("agent_start" | "agent_settled"), _) => {
                self.disable();
                *prompt = None;
                *reply = None;
            }
            _ => {}
        }
    }
}

pub(super) struct ProjectPrompt {
    id: String,
    text: String,
    provenance: Option<ProjectResultProvenance>,
    legacy_topic: Option<TopicLinkV2>,
    notice: Option<CoordinationNotice>,
    phase: Phase,
    pub(super) report_path: ReportPath,
    system: Option<u64>,
}

pub(super) struct ProjectOpening {
    pub(super) report_path: ReportPath,
    pub(super) prompt_id: String,
    pub(super) provenance: Option<ProjectResultProvenance>,
    pub(super) legacy_topic: Option<TopicLinkV2>,
    pub(super) notice: Option<CoordinationNotice>,
    pub(super) system: Option<u64>,
}

enum Phase {
    Ready,
    Prepared(u32),
    Compacting(u32),
    Receipt(u32),
    Running(u32),
    AgentStart,
    TurnStart,
    Opening { allow_system: bool },
    SystemEnd(u64),
    UserEnd(u64),
}

/// Read-only probes may interleave with the run edges without affecting them.
pub(super) fn read_only(command: &Value) -> bool {
    matches!(
        command.as_str(),
        Some(wire::GET_STATE | wire::GET_SESSION_STATS | wire::GET_COMMANDS)
    )
}

// Raw presence is only negative evidence. Even malformed legacy markers
// must not turn scoped text into an ordinary prompt or a restorable draft.
pub(super) fn has_legacy_topic(meta: &Value) -> bool {
    meta.get("topicOrigin").is_some() || meta.get("topicOriginV2").is_some()
}

impl ProjectPrompt {
    pub(super) fn from_input(
        root: &AgentId,
        r: &Value,
        id: &str,
        witness: &ProjectWitness,
        hydrating: bool,
    ) -> Option<Self> {
        let text = r["message"].as_str()?;
        let report = if hydrating { None } else { report_prompt(r) };
        let attachment = matches!(report, Some(ReportPrompt::Attachment));
        if !attachment && r["_meta"]["demi"].get("attachmentPromptExcerpt").is_some() {
            return None;
        }
        let (phase, report_path) = match witness.state {
            // The shim can write stdin before Pi binds session_start. Hold
            // just this one prompt; require the real ready/0 marker
            // before preparation/1, never infer an epoch from later traffic.
            WitnessState::New if report.is_some() => (Phase::Ready, ReportPath::ReportOnly),
            WitnessState::Active {
                attempt,
                phase: WitnessPhase::Idle,
                ..
            } => (
                Phase::Prepared(attempt.checked_add(1)?),
                match report {
                    Some(ReportPrompt::Attachment) => ReportPath::ReportOnly,
                    Some(_) => ReportPath::Eligible,
                    None => ReportPath::Strict,
                },
            ),
            _ => return None,
        };
        let raw = &r["_meta"]["demi"];
        let meta: DemiMeta = serde_json::from_value(raw.clone()).ok()?;
        let legacy_topic = if has_legacy_topic(raw) {
            // V9 wrote exactly one origin. Option<T>'s handling of explicit
            // null must not turn both keys or a mixed source into a proof.
            if raw.get("topicOrigin").is_some() == raw.get("topicOriginV2").is_some()
                || [
                    "projectResult",
                    "projectReplyTo",
                    "coordinationNotice",
                    "attachmentPromptExcerpt",
                ]
                .iter()
                .any(|key| raw.get(key).is_some())
                || r.get("streamingBehavior").is_some()
            {
                return None;
            }
            Some(meta.topic_link()?)
        } else {
            None
        };
        if !r["images"].is_null()
            || (legacy_topic.is_none()
                && !attachment
                && !matches!(r["streamingBehavior"].as_str(), Some("steer" | "followUp")))
        {
            return None;
        }
        let provenance = meta.project_result;
        if let Some(project) = &provenance
            && (meta.origin != Some(Origin::Demi)
                || &project.root_id != root
                || &project.lead_id == root
                || r["streamingBehavior"] != "followUp")
        {
            return None;
        }
        if let Some(link) = &legacy_topic
            && (meta.origin != Some(Origin::Human)
                || &link.scope.director_id != root
                || link.scope.lead_id.as_ref() == Some(root))
        {
            return None;
        }
        let notice = meta.coordination_notice;
        if let Some(notice) = &notice
            && (provenance.is_some()
                || meta.project_reply_to.is_some()
                || meta.origin != Some(Origin::Demi)
                || &notice.director_id != root
                || &notice.lead_id == root
                || r["streamingBehavior"] != "followUp")
        {
            return None;
        }
        Some(Self {
            id: id.to_owned(),
            text: text.to_owned(),
            provenance,
            legacy_topic,
            notice,
            phase,
            report_path,
            system: None,
        })
    }

    fn marker(slot: &mut Option<Self>, marker: Marker) {
        let Some(mut pending) = slot.take() else {
            return;
        };
        pending.phase = match (pending.phase, marker.kind) {
            (Phase::Ready, MarkerKind::Ready) => Phase::Prepared(1),
            (Phase::Prepared(attempt), MarkerKind::Prepared) if attempt == marker.attempt => {
                Phase::Receipt(attempt)
            }
            (Phase::Running(attempt), MarkerKind::Running) if attempt == marker.attempt => {
                Phase::AgentStart
            }
            _ => return,
        };
        *slot = Some(pending);
    }

    pub(super) fn observe(slot: &mut Option<Self>, r: &Value) -> Option<ProjectOpening> {
        let mut pending = slot.take()?;
        let kind = r["type"].as_str()?;
        let msg = &r["message"];
        pending.phase = match (pending.phase, kind) {
            (phase, "response") if read_only(&r["command"]) => phase,
            (phase, _) if pending.report_path.accept_metadata(r) => phase,
            (phase, "entry_appended")
                if matches!(
                    r["entry"]["type"].as_str(),
                    Some("model_change" | "thinking_level_change")
                ) =>
            {
                phase
            }
            // _prepareRun may compact once before before_agent_start.
            // Still require that exact preparation, receipt and opening.
            (Phase::Prepared(attempt), "compaction_start")
                if pending.report_path != ReportPath::Compacted
                    && pending.report_path.start_threshold(r) =>
            {
                Phase::Compacting(attempt)
            }
            (Phase::Compacting(attempt), "compaction_end") if threshold_succeeded(r) => {
                Phase::Prepared(attempt)
            }
            (Phase::Receipt(attempt), "response")
                if r["command"] == wire::PROMPT
                    && r["id"] == pending.id
                    && r["success"] == true
                    && r["data"]["disposition"] == "started" =>
            {
                Phase::Running(attempt)
            }
            (Phase::AgentStart, "agent_start") => Phase::TurnStart,
            (Phase::TurnStart, "turn_start") => Phase::Opening { allow_system: true },
            (Phase::Opening { allow_system: true }, "message_start") if msg["role"] == "system" => {
                Phase::SystemEnd(msg["timestamp"].as_u64()?)
            }
            (Phase::SystemEnd(at), "message_end")
                if msg["role"] == "system" && msg["timestamp"].as_u64() == Some(at) =>
            {
                pending.system = Some(at);
                Phase::Opening {
                    allow_system: false,
                }
            }
            (Phase::Opening { .. }, "message_start") if intact_user(msg, &pending.text) => {
                Phase::UserEnd(msg["timestamp"].as_u64()?)
            }
            (Phase::UserEnd(at), "message_end")
                if msg["timestamp"].as_u64() == Some(at) && intact_user(msg, &pending.text) =>
            {
                return Some(ProjectOpening {
                    report_path: pending.report_path,
                    prompt_id: pending.id,
                    // Extra report evidence must not restore even the opening's
                    // source annotation, let alone a reply link.
                    provenance: pending
                        .provenance
                        .filter(|_| !pending.report_path.report_only()),
                    legacy_topic: pending.legacy_topic,
                    notice: pending.notice,
                    system: pending.system,
                });
            }
            _ => return None,
        };
        *slot = Some(pending);
        None
    }
}

// A consistency check on the already-correlated opening message, not an
// envelope classifier. Images or rewritten content make the item ambiguous.
fn intact_user(msg: &Value, text: &str) -> bool {
    msg["role"] == "user"
        && msg["content"].as_array().is_some_and(
            |blocks| matches!(&blocks[..], [b] if b["type"] == "text" && b["text"] == text),
        )
}
