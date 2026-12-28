//! A live review witness is distinct from both prompt acceptance and
//! transcript attribution. Keep the short-lived finalized user/receipt
//! join and the private execution markers out of the display path.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::Value;

use crate::driver::ReviewWitness;

use super::{Decoded, wire};

const EXECUTION_KEY: &str = "demi.artifact_execution.v1";
const MAX_OPEN_EXECUTIONS: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Disposition {
    Started,
    Queued,
}

impl Disposition {
    pub(super) fn from_response(r: &Value) -> Option<Self> {
        if r["success"] != true {
            return None;
        }
        match r["data"]["disposition"].as_str()? {
            "started" => Some(Self::Started),
            "queued" => Some(Self::Queued),
            _ => None,
        }
    }
}

pub(super) struct UserPrompt {
    pub id: String,
    pub disposition: Disposition,
    pub awaiting_receipt: bool,
}

#[derive(Default)]
enum UserPair {
    #[default]
    Empty,
    Plain(Value),
    Uncertain,
}

#[derive(Default)]
pub(super) struct Review {
    in_agent: bool,
    user: UserPair,
    /// A completed user pair can lead its receipt, but only until a new
    /// input or boundary, never across settlement or into a different run.
    early: Option<UserPrompt>,
    executing: HashSet<String>,
    input_boundary: bool,
}

impl Review {
    fn clear(&mut self) {
        self.early = None;
        self.user = UserPair::Empty;
        self.executing.clear();
    }

    pub(super) fn boundary(&mut self, out: &mut Vec<Decoded>) {
        self.clear();
        self.input_boundary = false;
        if !matches!(out.last(), Some(Decoded::Review(ReviewWitness::Boundary))) {
            out.push(Decoded::Review(ReviewWitness::Boundary));
        }
    }

    pub(super) fn agent_edge(&mut self, start: bool, out: &mut Vec<Decoded>) {
        self.in_agent = start;
        self.boundary(out);
    }

    pub(super) fn turn_edge(&mut self, out: &mut Vec<Decoded>) {
        if !self.executing.is_empty() {
            // Tool invocations cannot outlive the Pi model turn. A missing
            // end witness invalidates rather than indefinitely extending it.
            self.boundary(out);
        } else {
            self.user = UserPair::Empty;
            self.early = None;
        }
    }

    pub(super) fn invalidate_input(&mut self) {
        self.clear();
        self.input_boundary = true;
    }

    pub(super) fn take_boundary(&mut self) -> bool {
        std::mem::take(&mut self.input_boundary)
    }

    pub(super) fn flush_boundary(&mut self, out: &mut Vec<Decoded>) {
        if self.take_boundary() {
            out.push(Decoded::Review(ReviewWitness::Boundary));
        }
    }

    pub(super) fn user_start(&mut self, msg: &Value, out: &mut Vec<Decoded>) {
        self.early = None;
        self.executing.clear();
        self.user = if self.in_agent && matches!(self.user, UserPair::Empty) && plain_user(msg) {
            UserPair::Plain(msg.clone())
        } else {
            UserPair::Uncertain
        };
        out.push(Decoded::Review(ReviewWitness::Input(None)));
    }

    pub(super) fn finalized_user(&mut self, msg: &Value) -> bool {
        self.in_agent
            && matches!(std::mem::take(&mut self.user), UserPair::Plain(start) if start == *msg)
    }

    pub(super) fn user_end(&mut self, prompt: Option<UserPrompt>, out: &mut Vec<Decoded>) {
        self.executing.clear();
        let id = match prompt {
            Some(p) if !p.awaiting_receipt => {
                self.early = None;
                Some(p.id)
            }
            early => {
                self.early = early;
                None
            }
        };
        out.push(Decoded::Review(ReviewWitness::Input(id)));
    }

    pub(super) fn prompt_response(
        &mut self,
        r: &Value,
        known: bool,
        opening_in_progress: bool,
        out: &mut Vec<Decoded>,
    ) {
        let (Some(id), Some(disposition)) = (r["id"].as_str(), Disposition::from_response(r))
        else {
            self.boundary(out);
            return;
        };
        if !known {
            self.boundary(out);
            return;
        }
        if let Some(p) = self.early.take_if(|p| p.id == id) {
            if self.in_agent
                && p.disposition == disposition
                && (disposition != Disposition::Queued
                    || out
                        .iter()
                        .any(|d| matches!(d, Decoded::Consumed(consumed) if consumed == id)))
            {
                out.push(Decoded::Review(ReviewWitness::Input(Some(p.id))));
            } else {
                self.boundary(out);
            }
        } else if disposition == Disposition::Started && !opening_in_progress {
            self.boundary(out);
        }
    }

    pub(super) fn marker(&mut self, r: &Value, out: &mut Vec<Decoded>) -> bool {
        if r["type"] != "extension_ui_request" || r["statusKey"] != EXECUTION_KEY {
            return false;
        }
        // Intercept even malformed reserved statuses. They are never UI,
        // transcript or raw events. A tool name, arguments, and message
        // text are not a substitute for the bridge's invocation marker.
        let marker = r["statusText"]
            .as_str()
            .filter(|text| r["method"] == "setStatus" && text.len() <= 128)
            .and_then(|text| serde_json::from_str::<Marker>(text).ok())
            .filter(|marker| uuid_v4(&marker.id));
        match marker {
            Some(Marker {
                kind: Kind::Start,
                id,
            }) if self.in_agent && matches!(self.user, UserPair::Empty) => {
                if self.executing.len() < MAX_OPEN_EXECUTIONS && self.executing.insert(id.clone()) {
                    // A receipt arriving in the middle of a tool invocation
                    // cannot retrospectively authorize that invocation.
                    self.early = None;
                    out.push(Decoded::Review(ReviewWitness::Executing(id)));
                } else {
                    self.boundary(out);
                }
            }
            Some(Marker {
                kind: Kind::End,
                id,
            }) => {
                if self.executing.remove(&id) {
                    out.push(Decoded::Review(ReviewWitness::Finished(id)));
                } else if !self.executing.is_empty() {
                    self.boundary(out);
                }
            }
            _ => self.boundary(out),
        }
        true
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    kind: Kind,
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Start,
    End,
}

fn uuid_v4(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(idx, b)| match idx {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

fn plain_user(msg: &Value) -> bool {
    // Pi emits one text block. Also accept the simple string representation
    // when the positive modern receipt is present, not arbitrary text
    // projected out of an image, rich block, or rewritten message.
    if msg["timestamp"].as_u64().is_none() && msg.get("timestamp").is_some() {
        return false;
    }
    if !msg.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|k| matches!(k.as_str(), "role" | "content" | "timestamp"))
    }) {
        return false;
    }
    if msg["content"].is_string() {
        return true;
    }
    matches!(msg["content"].as_array().map(Vec::as_slice), Some([block])
        if block["type"] == "text" && block["text"].is_string()
        && block.as_object().is_some_and(|fields| fields.len() == 2))
}

pub(super) fn plain_prompt(r: &Value) -> bool {
    r["type"] == wire::PROMPT
        && r["id"].as_str().is_some_and(|id| !id.is_empty())
        && r["message"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && !s.trim_start().starts_with('/'))
        && r.as_object().is_some_and(|fields| {
            fields.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "type" | "id" | "message" | "streamingBehavior" | "_meta"
                )
            })
        })
        && (r.get("streamingBehavior").is_none()
            || matches!(r["streamingBehavior"].as_str(), Some("steer" | "followUp")))
}

pub(super) fn safe_input(r: &Value) -> bool {
    if r["type"] == wire::PROMPT {
        return plain_prompt(r);
    }
    match r["type"].as_str() {
        Some(wire::EXTENSION_UI_RESPONSE) => r["cancelled"] != true,
        Some(
            wire::GET_STATE
            | wire::GET_ENTRIES
            | wire::GET_COMMANDS
            | wire::GET_SESSION_STATS
            | wire::GET_LAST_ASSISTANT_TEXT
            | wire::GET_AVAILABLE_MODELS
            | wire::GET_AVAILABLE_THINKING_LEVELS
            | wire::EXPORT_HTML
            | wire::SET_SESSION_NAME,
        ) => true,
        _ => false,
    }
}
